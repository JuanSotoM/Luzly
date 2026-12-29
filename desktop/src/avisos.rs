//! Cuándo avisar de que alguien entró en junta. Lógica pura: compara lo que se veía con lo que
//! se ve; mostrar la notificación es cosa de [`crate::plataforma::notificacion`].
use std::collections::HashMap;
use std::time::{Duration, Instant};

use luz_nucleo::protocolo::{Disponibilidad, EstadoUsuario};

use crate::vista::{Vista, texto_general};

/// Quien vuelve a estar en junta antes de esto sigue en la misma: algunas aplicaciones sueltan
/// el micrófono al silenciarlo.
const MISMA_JUNTA: Duration = Duration::from_secs(5 * 60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notificacion {
    pub titulo: String,
    pub cuerpo: String,
}

/// Recuerda cuándo salió cada persona de su última junta.
#[derive(Default)]
pub struct Avisador {
    salidas: HashMap<String, Instant>,
}

impl Avisador {
    /// Registra el paso de una vista a la siguiente y devuelve de quién hay que avisar. Hay que
    /// llamarla siempre, aunque los avisos estén apagados, para no perder las salidas.
    ///
    /// Solo cuenta quien estaba libre o sin confirmar. Quien aparece ya en junta tras estar
    /// desconectado no acaba de entrar: se reinició la luz o despertó su computadora.
    pub fn comparar(&mut self, antes: &Vista, ahora: &Vista, hora: Instant) -> Vec<Notificacion> {
        // Recién conectados no hay con qué comparar: lo que se ve pudo pasar hace rato.
        let (Some(a), Some(b)) = (antes.vigente(), ahora.vigente()) else {
            return Vec::new();
        };
        let mut avisos = Vec::new();
        for u in b.usuarios.iter().filter(|u| u.id != ahora.mi_id) {
            let Some(previo) = a.usuarios.iter().find(|x| x.id == u.id) else {
                continue;
            };
            match (previo.estado, u.estado) {
                (EstadoUsuario::EnJunta, EstadoUsuario::EnJunta) => {}
                (EstadoUsuario::EnJunta, _) => {
                    self.salidas.insert(u.id.clone(), hora);
                }
                (EstadoUsuario::Libre | EstadoUsuario::Desconocido, EstadoUsuario::EnJunta) => {
                    let sigue = self
                        .salidas
                        .remove(&u.id)
                        .is_some_and(|t| hora.saturating_duration_since(t) < MISMA_JUNTA);
                    // Quien está en junta puede estar compartiendo pantalla: no se le interrumpe.
                    if !sigue && ahora.propio != Disponibilidad::EnJunta {
                        avisos.push(Notificacion {
                            titulo: format!("{} entró en junta", u.nombre),
                            cuerpo: format!("Oficina: {}", texto_general(b)),
                        });
                    }
                }
                _ => {}
            }
        }
        avisos
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vista::Conexion;
    use EstadoUsuario::*;
    use luz_nucleo::protocolo::{Color, EstadoGeneral, General, Global, Instantanea, Usuario};

    /// Yo (libre) y Ana en el estado indicado.
    fn vista(ana: EstadoUsuario) -> Vista {
        let u = |id: &str, nombre: &str, estado| Usuario {
            id: id.into(),
            nombre: nombre.into(),
            color: Color([1, 2, 3]),
            estado,
            visto_hace_s: None,
        };
        Vista {
            conexion: Conexion::Conectado,
            mi_id: "yo".into(),
            propio: Disponibilidad::Libre,
            datos: Some(Instantanea {
                protocolo: 1,
                arranque: 1,
                rev: 1,
                usuarios: vec![u("yo", "Juan", Libre), u("a", "Ana", ana)],
                global: Global {
                    libre: Color([255; 3]),
                    multiple: Color([255, 0, 0]),
                    version: 1,
                },
                general: General {
                    estado: EstadoGeneral::Individual,
                    en_junta: 1,
                    color: None,
                    manual: false,
                },
            }),
        }
    }

    /// Cuántos avisos produce una secuencia de vistas, cada una con su segundo.
    fn avisos(pasos: &[(u64, Vista)]) -> usize {
        let (t, mut a) = (Instant::now(), Avisador::default());
        pasos
            .windows(2)
            .map(|p| {
                a.comparar(&p[0].1, &p[1].1, t + Duration::from_secs(p[1].0))
                    .len()
            })
            .sum()
    }

    #[test]
    fn avisa_al_entrar_y_solo_una_vez() {
        let mut a = Avisador::default();
        let n = a.comparar(&vista(Libre), &vista(EnJunta), Instant::now());
        assert_eq!(
            n,
            [Notificacion {
                titulo: "Ana entró en junta".into(),
                cuerpo: "Oficina: 1 persona en junta".into(),
            }]
        );
        let p = [(0, vista(Libre)), (1, vista(EnJunta)), (2, vista(EnJunta))];
        assert_eq!(avisos(&p), 1);
        assert_eq!(avisos(&[(0, vista(Desconocido)), (1, vista(EnJunta))]), 1);
    }

    #[test]
    fn quien_aparece_ya_en_junta_no_acaba_de_entrar() {
        assert_eq!(avisos(&[(0, vista(Desconectado)), (1, vista(EnJunta))]), 0);
        // Alguien nuevo en la lista, sin estado anterior.
        let mut sin_ana = vista(Libre);
        sin_ana.datos.as_mut().unwrap().usuarios.pop();
        assert_eq!(avisos(&[(0, sin_ana), (1, vista(EnJunta))]), 0);
    }

    #[test]
    fn al_recuperar_la_conexion_no_hay_avisos() {
        let caida = Vista {
            conexion: Conexion::SinConexion("x".into()),
            ..vista(Libre)
        };
        assert_eq!(
            avisos(&[(0, vista(Libre)), (1, caida), (9, vista(EnJunta))]),
            0
        );
    }

    #[test]
    fn soltar_el_microfono_un_momento_no_es_otra_junta() {
        let p = |vuelve: u64| {
            [
                (0, vista(Libre)),
                (1, vista(EnJunta)),
                (1000, vista(Libre)),
                (1000 + vuelve, vista(EnJunta)),
            ]
        };
        assert_eq!(avisos(&p(299)), 1);
        assert_eq!(avisos(&p(300)), 2);
    }

    #[test]
    fn reiniciar_la_aplicacion_en_plena_junta_no_avisa_a_los_demas() {
        let p = [
            (0, vista(EnJunta)),
            (1, vista(Desconectado)),
            (2, vista(Desconocido)),
            (3, vista(EnJunta)),
        ];
        assert_eq!(avisos(&p), 0);
    }

    #[test]
    fn ni_sobre_mi_ni_mientras_estoy_en_junta() {
        let mut yo = vista(Libre);
        yo.datos.as_mut().unwrap().usuarios[0].estado = EnJunta;
        assert_eq!(avisos(&[(0, vista(Libre)), (1, yo)]), 0);
        let ocupado = Vista {
            propio: Disponibilidad::EnJunta,
            ..vista(EnJunta)
        };
        assert_eq!(avisos(&[(0, vista(Libre)), (1, ocupado)]), 0);
    }
}
