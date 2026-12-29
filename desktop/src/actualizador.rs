//! Versiones nuevas desde las publicaciones de GitHub: busca, descarga, comprueba y deja lista
//! la instalación. Aplicarla es cosa de [`crate::plataforma::instalacion`], al salir.
//!
//! La confianza viene de HTTPS y del repositorio, que es fijo: cada archivo se compara con el
//! SHA-256 que GitHub calcula al subirlo. Quien pueda publicar ahí puede instalar en todas las
//! computadoras.
use std::fmt;
use std::fs::{self, File};
use std::io::{self, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::plataforma::instalacion::{Destino, Preparada};

const PUBLICACIONES: &str = "https://api.github.com/repos/JuanSotoM/Luzly/releases?per_page=30";
const DESCARGAS: &str = "https://github.com/JuanSotoM/Luzly/releases/download/";
/// El repositorio también guarda el firmware: solo cuentan las versiones de escritorio.
const ETIQUETA: &str = "escritorio-v";
/// Al arrancar no se compite con la conexión a la luz.
const PRIMERA: Duration = Duration::from_secs(60);
const CADA: Duration = Duration::from_secs(6 * 60 * 60);
const MAX_RESPUESTA: u64 = 4 * 1024 * 1024;
const MAX_PAQUETE: u64 = 200 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version(u32, u32, u32);

impl Version {
    /// La de este programa.
    pub fn actual() -> Self {
        // Cargo ya exige que la versión del paquete sea válida.
        env!("CARGO_PKG_VERSION").parse().unwrap_or(Self(0, 0, 0))
    }
}

impl FromStr for Version {
    type Err = ();
    /// Solo `a.b.c`: las versiones preliminares no se ofrecen.
    fn from_str(s: &str) -> Result<Self, ()> {
        let mut n = s.split('.').map(|p| {
            let cifras = !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit());
            cifras.then(|| p.parse().ok()).flatten()
        });
        match (n.next(), n.next(), n.next(), n.next()) {
            (Some(Some(a)), Some(Some(b)), Some(Some(c)), None) => Ok(Self(a, b, c)),
            _ => Err(()),
        }
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// Lo que se le cuenta a la persona.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Estado {
    #[default]
    SinRevisar,
    Buscando,
    Descargando(Version),
    /// Descargada y comprobada: falta reiniciar la aplicación.
    Lista(Version),
    AlDia,
    Error(String),
}

pub enum Aviso {
    Estado(Estado),
    Lista(Preparada),
}

pub enum Orden {
    /// La persona lo pidió.
    Revisar,
    Automatico(bool),
}

#[derive(Deserialize)]
struct Publicacion {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    assets: Vec<Archivo>,
}

#[derive(Deserialize)]
struct Archivo {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Debug, PartialEq, Eq)]
struct Novedad {
    version: Version,
    nombre: String,
    url: String,
    sha256: String,
}

/// Como los nombran los guiones de `empaquetado/`.
fn nombre_paquete(v: Version) -> String {
    if cfg!(target_os = "macos") {
        format!("luzly-{v}-macos.dmg")
    } else if cfg!(windows) {
        format!("luzly-{v}-windows-x64.exe")
    } else {
        format!("luzly-{v}-linux-{}.tar.gz", std::env::consts::ARCH)
    }
}

/// La versión más alta, posterior a `actual`, que tenga paquete para este sistema.
fn elegir(p: Vec<Publicacion>, actual: Version, descargas: &str) -> Option<Novedad> {
    p.into_iter()
        .filter(|p| !p.draft && !p.prerelease)
        .filter_map(|p| {
            let version: Version = p.tag_name.strip_prefix(ETIQUETA)?.parse().ok()?;
            let nombre = nombre_paquete(version);
            let a = p.assets.into_iter().find(|a| a.name == nombre)?;
            // Sin huella no hay nada que comprobar: como si no existiera.
            let sha256 = a.digest?.strip_prefix("sha256:")?.to_ascii_lowercase();
            (version > actual && a.browser_download_url.starts_with(descargas)).then_some(Novedad {
                version,
                nombre,
                url: a.browser_download_url,
                sha256,
            })
        })
        .max_by_key(|n| n.version)
}

/// De dónde se leen las versiones.
struct Origen {
    publicaciones: String,
    descargas: String,
    primera: Duration,
    solo_https: bool,
}

impl Origen {
    fn nuevo() -> Self {
        // Para probar una actualización completa contra un servidor local. En los programas
        // publicados no existe: siempre es GitHub.
        #[cfg(debug_assertions)]
        if let Ok(base) = std::env::var("LUZLY_PUBLICACIONES") {
            return Self {
                publicaciones: format!("{base}/releases"),
                descargas: format!("{base}/download/"),
                primera: Duration::from_secs(1),
                solo_https: false,
            };
        }
        Self {
            publicaciones: PUBLICACIONES.into(),
            descargas: DESCARGAS.into(),
            primera: PRIMERA,
            solo_https: true,
        }
    }

    fn agente(&self) -> ureq::Agent {
        ureq::Agent::config_builder()
            .https_only(self.solo_https)
            .tls_config(tls())
            .user_agent(concat!("luzly/", env!("CARGO_PKG_VERSION")))
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(15 * 60)))
            .build()
            .into()
    }

    fn buscar(&self, actual: Version) -> Result<Option<Novedad>, String> {
        let mut r = self
            .agente()
            .get(&self.publicaciones)
            .header("Accept", "application/vnd.github+json")
            .call()
            .map_err(|e| format!("no se pudo consultar GitHub: {e}"))?;
        let p = r
            .body_mut()
            .with_config()
            .limit(MAX_RESPUESTA)
            .read_json()
            .map_err(|e| format!("respuesta inesperada de GitHub: {e}"))?;
        Ok(elegir(p, actual, &self.descargas))
    }

    fn descargar(&self, n: &Novedad, carpeta: &Path) -> Result<PathBuf, String> {
        let fallo = |e: io::Error| format!("no se pudo descargar {}: {e}", n.nombre);
        fs::create_dir_all(carpeta).map_err(fallo)?;
        let ruta = carpeta.join(&n.nombre);
        let mut r = self
            .agente()
            .get(&n.url)
            .call()
            .map_err(|e| format!("no se pudo descargar {}: {e}", n.nombre))?;
        let mut cuerpo = r.body_mut().with_config().limit(MAX_PAQUETE).reader();
        let mut archivo = File::create(&ruta).map_err(fallo)?;
        let (mut huella, mut parte) = (Sha256::new(), vec![0u8; 64 * 1024]);
        loop {
            let k = cuerpo.read(&mut parte).map_err(fallo)?;
            if k == 0 {
                break;
            }
            huella.update(&parte[..k]);
            archivo.write_all(&parte[..k]).map_err(fallo)?;
        }
        archivo.sync_all().map_err(fallo)?;
        let obtenida: String = huella
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if obtenida != n.sha256 {
            let _ = fs::remove_file(&ruta);
            return Err(format!("{} llegó dañado; no se instala", n.nombre));
        }
        Ok(ruta)
    }
}

/// macOS y Windows usan su propio TLS y sus certificados. En Linux va incluido, para no
/// depender de la versión de OpenSSL de cada distribución.
fn tls() -> ureq::tls::TlsConfig {
    let c = ureq::tls::TlsConfig::builder();
    #[cfg(not(target_os = "linux"))]
    let c = c
        .provider(ureq::tls::TlsProvider::NativeTls)
        .root_certs(ureq::tls::RootCerts::PlatformVerifier);
    c.build()
}

/// Lanza el actualizador. `fallida` es la versión cuya instalación no llegó a completarse: solo
/// se vuelve a intentar si la persona lo pide.
pub fn iniciar(
    carpeta: &Path,
    mut automatico: bool,
    fallida: Option<Version>,
    avisar: impl Fn(Aviso) + Send + 'static,
) -> io::Result<Sender<Orden>> {
    let carpeta = carpeta.join("actualizacion");
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("actualizador".into())
        .spawn(move || {
            let origen = Origen::nuevo();
            let mut espera = origen.primera;
            loop {
                let orden = if automatico {
                    rx.recv_timeout(espera)
                } else {
                    rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                let manual = match orden {
                    Ok(Orden::Revisar) => true,
                    Ok(Orden::Automatico(a)) => {
                        automatico = a;
                        espera = origen.primera;
                        continue;
                    }
                    Err(RecvTimeoutError::Timeout) => false,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                espera = CADA;
                let omitir = fallida.filter(|_| !manual);
                match revisar(&origen, &carpeta, omitir, &avisar) {
                    Ok(Some(p)) => {
                        // Con una versión lista no hay más que buscar hasta reiniciar.
                        avisar(Aviso::Lista(p));
                        return;
                    }
                    Ok(None) => avisar(Aviso::Estado(Estado::AlDia)),
                    Err(e) => {
                        tracing::warn!(error = %e, "actualización");
                        // Lo que nadie pidió no molesta: se reintenta después.
                        avisar(Aviso::Estado(if manual {
                            Estado::Error(e)
                        } else {
                            Estado::SinRevisar
                        }));
                    }
                }
            }
        })?;
    Ok(tx)
}

fn revisar(
    origen: &Origen,
    carpeta: &Path,
    omitir: Option<Version>,
    avisar: &impl Fn(Aviso),
) -> Result<Option<Preparada>, String> {
    let destino = Destino::detectar()?;
    destino.limpiar();
    let _ = fs::remove_dir_all(carpeta);
    avisar(Aviso::Estado(Estado::Buscando));
    let Some(n) = origen.buscar(Version::actual())? else {
        return Ok(None);
    };
    if omitir == Some(n.version) {
        return Err(format!("la {} no se pudo instalar antes", n.version));
    }
    tracing::info!(version = %n.version, "hay una versión nueva");
    avisar(Aviso::Estado(Estado::Descargando(n.version)));
    let paquete = origen.descargar(&n, carpeta)?;
    let p = destino.preparar(&paquete, n.version)?;
    tracing::info!(version = %n.version, "versión nueva lista para instalar");
    Ok(Some(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        s.parse().unwrap()
    }

    fn publicacion(etiqueta: &str) -> Publicacion {
        let version = etiqueta.rsplit('v').next().unwrap();
        let nombre = nombre_paquete(version.parse().unwrap_or(Version(0, 0, 0)));
        Publicacion {
            tag_name: etiqueta.into(),
            draft: false,
            prerelease: false,
            assets: vec![Archivo {
                browser_download_url: format!("{DESCARGAS}{etiqueta}/{nombre}"),
                name: nombre,
                digest: Some("sha256:AB12".into()),
            }],
        }
    }

    fn elegida(p: Vec<Publicacion>) -> Option<Version> {
        elegir(p, v("0.3.0"), DESCARGAS).map(|n| n.version)
    }

    #[test]
    fn versiones() {
        assert!(v("0.10.0") > v("0.9.9") && v("1.0.0") > v("0.99.99"));
        assert_eq!(v("1.2.3").to_string(), "1.2.3");
        for mala in [
            "",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1.2.3-beta",
            "+1.2.3",
            "1..3",
        ] {
            assert!(mala.parse::<Version>().is_err(), "{mala}");
        }
        assert_eq!(Version::actual().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn se_elige_la_mas_alta_y_nunca_una_anterior() {
        let p = |e: &[&str]| elegida(e.iter().map(|e| publicacion(e)).collect());
        let todas = [
            "escritorio-v0.4.0",
            "escritorio-v0.10.0",
            "escritorio-v0.5.0",
        ];
        assert_eq!(p(&todas), Some(v("0.10.0")));
        assert_eq!(p(&["escritorio-v0.3.0", "escritorio-v0.2.0"]), None);
        // El firmware se publica en el mismo repositorio.
        assert_eq!(p(&["firmware-v9.0.0", "v9.0.0"]), None);
    }

    #[test]
    fn se_ignora_lo_que_no_esta_publicado_o_no_se_puede_comprobar() {
        let con = |cambio: fn(&mut Publicacion)| {
            let mut p = publicacion("escritorio-v0.4.0");
            cambio(&mut p);
            elegida(vec![p])
        };
        assert_eq!(con(|_| {}), Some(v("0.4.0")));
        assert_eq!(con(|p| p.draft = true), None);
        assert_eq!(con(|p| p.prerelease = true), None);
        assert_eq!(con(|p| p.assets[0].digest = None), None);
        assert_eq!(con(|p| p.assets[0].digest = Some("md5:ab".into())), None);
        assert_eq!(con(|p| p.assets[0].name = "otro.zip".into()), None);
        assert_eq!(
            con(|p| p.assets[0].browser_download_url = "https://ejemplo.com/x".into()),
            None
        );
    }

    #[test]
    fn un_archivo_alterado_no_se_acepta() {
        use std::net::TcpListener;
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        std::thread::spawn(move || {
            for s in l.incoming().take(2) {
                let mut s = s.unwrap();
                let _ = s.read(&mut [0u8; 2048]);
                s.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nhola",
                )
                .unwrap();
            }
        });
        let origen = Origen {
            publicaciones: String::new(),
            descargas: String::new(),
            primera: Duration::ZERO,
            solo_https: false,
        };
        let d = std::env::temp_dir().join(format!("luzly-descarga-{}", std::process::id()));
        let mut n = Novedad {
            version: v("0.4.0"),
            nombre: "paquete".into(),
            url: base,
            sha256: "b221d9dbb083a7f33428d7c2a3c3198ae925614d70210e28716ccaa7cd4ddb79".into(),
        };
        let ruta = origen.descargar(&n, &d).unwrap();
        assert_eq!(fs::read(&ruta).unwrap(), b"hola");
        n.sha256 = "00".repeat(32);
        assert!(origen.descargar(&n, &d).unwrap_err().contains("dañado"));
        assert!(!ruta.exists());
        fs::remove_dir_all(d).unwrap();
    }

    #[test]
    #[ignore = "consulta GitHub"]
    fn github_responde_y_se_entiende() {
        let o = Origen::nuevo();
        assert_eq!(o.publicaciones, PUBLICACIONES);
        assert_eq!(o.buscar(Version(u32::MAX, 0, 0)), Ok(None));
    }

    #[test]
    fn lo_publicado_exige_https() {
        let mut o = Origen::nuevo();
        assert!(o.solo_https);
        o.publicaciones = "http://127.0.0.1:1/".into();
        assert!(o.buscar(Version::actual()).is_err());
    }
}
