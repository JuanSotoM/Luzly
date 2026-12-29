//! Ensamblado: el hilo principal es dueño de la bandeja y la ventana (macOS lo exige); la red
//! y la detección viven en sus hilos y se comunican por mensajes.
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use luz_nucleo::protocolo::Disponibilidad;
use tokio::sync::{mpsc, watch};
use tray_icon::menu::MenuEvent;
use tray_icon::{Icon, TrayIcon, TrayIconBuilder};
use winit::application::ApplicationHandler;
use winit::event::{StartCause, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::window::WindowId;

use crate::actualizador::{self, Estado, Version};
use crate::ajustes::{Ajustes, Preferencias};
use crate::avisos::Avisador;
use crate::deteccion;
use crate::plataforma::instalacion::Preparada;
use crate::plataforma::{inicio_auto, notificacion, tema};
use crate::red::{self, Aviso, Orden};
use crate::ui::Local;
use crate::ui::icono::{self, Fondo, Icono};
use crate::ui::menu::{self, Modelo};
use crate::ui::ventana::{Accion, Formulario, Ventana};
use crate::vista::{Conexion, Vista};

/// Margen para despedirse del dispositivo al salir.
const LIMITE_DESPEDIDA: Duration = Duration::from_secs(2);
const LADO_ICONO: u32 = if cfg!(windows) { 32 } else { 44 };
/// macOS da 22 puntos de alto; con margen, el arco queda del tamaño de los demás iconos.
const OCUPA: f32 = if cfg!(target_os = "macos") { 0.82 } else { 1.0 };

pub enum Evento {
    Red(Aviso),
    Menu(MenuEvent),
    Repintar(Duration),
    Actualizacion(actualizador::Aviso),
}

struct App {
    carpeta: PathBuf,
    ajustes: Ajustes,
    vista: Vista,
    inicio_auto: bool,
    ordenes: mpsc::UnboundedSender<Orden>,
    hilo_red: Option<JoinHandle<()>>,
    proxy: EventLoopProxy<Evento>,
    bandeja: Option<TrayIcon>,
    pintado: Option<((Icono, Fondo), Modelo)>,
    ventana: Option<Ventana>,
    /// Vive más que la ventana: conserva el resultado de lo último que se intentó guardar.
    formulario: Formulario,
    aviso: Option<String>,
    avisador: Avisador,
    actualizador: Sender<actualizador::Orden>,
    actualizacion: Estado,
    preparada: Option<Preparada>,
    /// Se eligió salir para instalar la versión preparada.
    instalar: bool,
    /// Mantiene abierto el canal del estado propio aunque termine el hilo de detección.
    _propio: watch::Sender<Disponibilidad>,
}

pub fn ejecutar(
    carpeta: PathBuf,
    mut ajustes: Ajustes,
) -> Result<Option<Preparada>, Box<dyn std::error::Error>> {
    let mut constructor = EventLoop::<Evento>::with_user_event();
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        // Solo barra de menús: sin icono en el Dock.
        constructor.with_activation_policy(ActivationPolicy::Accessory);
    }
    let eventos = constructor.build()?;
    let proxy = eventos.create_proxy();

    let (propio_tx, propio) = watch::channel(Disponibilidad::Desconocido);
    let propio_vivo = propio_tx.clone();
    deteccion::iniciar(move |d| {
        propio_tx.send_replace(d);
    })?;

    let (ordenes, rx) = mpsc::unbounded_channel();
    let (p, a) = (proxy.clone(), ajustes.clone());
    let vista = Vista {
        conexion: if ajustes.dispositivo.is_some() {
            Conexion::Conectando
        } else {
            Conexion::SinConfigurar
        },
        mi_id: ajustes.id.clone(),
        propio: Disponibilidad::Desconocido,
        datos: None,
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let hilo_red = std::thread::Builder::new()
        .name("red".into())
        .spawn(move || {
            runtime.block_on(red::correr(a, rx, propio, move |aviso| {
                let _ = p.send_event(Evento::Red(aviso));
            }));
            // No esperar a una búsqueda o un registro que siga en curso.
            runtime.shutdown_background();
        })?;

    let p = proxy.clone();
    MenuEvent::set_event_handler(Some(Arc::new(move |e| {
        let _ = p.send_event(Evento::Menu(e));
    })));

    let fallida = instalacion_fallida(&mut ajustes, &carpeta);
    let p = proxy.clone();
    let actualizador = actualizador::iniciar(
        &carpeta,
        ajustes.preferencias.actualizar,
        fallida,
        move |a| {
            let _ = p.send_event(Evento::Actualizacion(a));
        },
    )?;

    let mut app = App {
        carpeta,
        ajustes,
        vista,
        inicio_auto: inicio_auto::activado(),
        ordenes,
        hilo_red: Some(hilo_red),
        proxy,
        bandeja: None,
        pintado: None,
        ventana: None,
        formulario: Formulario::default(),
        aviso: None,
        avisador: Avisador::default(),
        actualizador,
        actualizacion: Estado::default(),
        preparada: None,
        instalar: false,
        _propio: propio_vivo,
    };
    eventos.run_app(&mut app)?;
    Ok(app.preparada.filter(|_| app.instalar))
}

/// Resuelve la instalación que se empezó antes de este arranque. Devuelve su versión si no
/// llegó a completarse.
fn instalacion_fallida(ajustes: &mut Ajustes, carpeta: &Path) -> Option<Version> {
    let v = ajustes.instalando.as_ref()?.parse().ok();
    let fallida = v.filter(|v| *v > Version::actual());
    match fallida {
        Some(v) => tracing::warn!(version = %v, "la última actualización no se completó"),
        None => {
            ajustes.instalando = None;
            if let Err(e) = ajustes.guardar(carpeta) {
                tracing::warn!(error = %e, "no se pudieron guardar los ajustes");
            }
        }
    }
    fallida
}

impl App {
    fn local(&self) -> Local<'_> {
        Local {
            inicio_auto: self.inicio_auto,
            preferencias: self.ajustes.preferencias,
            actualizacion: &self.actualizacion,
            dispositivo: self.ajustes.dispositivo.as_ref(),
        }
    }

    /// Actualiza el icono y el menú, solo si cambió lo que muestran.
    fn refrescar_bandeja(&mut self) {
        let Some(b) = &self.bandeja else { return };
        let nuevo = (
            (Icono::de(&self.vista), tema::fondo(b)),
            menu::modelo(&self.vista, &self.local(), self.aviso.as_deref()),
        );
        if self.pintado.as_ref() == Some(&nuevo) {
            return;
        }
        let (icono_antes, modelo_antes) = self.pintado.take().unzip();
        if icono_antes != Some(nuevo.0) {
            match Icon::from_rgba(
                icono::dibujar(nuevo.0.0, nuevo.0.1, LADO_ICONO, OCUPA),
                LADO_ICONO,
                LADO_ICONO,
            ) {
                Ok(i) => {
                    if let Err(e) = b.set_icon(Some(i)) {
                        tracing::warn!(error = %e, "no se pudo cambiar el icono");
                    }
                }
                Err(e) => tracing::error!(error = %e, "icono inválido"),
            }
        }
        if modelo_antes.as_ref() != Some(&nuevo.1) {
            match menu::construir(&nuevo.1) {
                Ok(m) => b.set_menu(Some(Box::new(m))),
                Err(e) => tracing::error!(error = %e, "no se pudo construir el menú"),
            }
            let _ = b.set_tooltip(Some(&nuevo.1.resumen));
        }
        tracing::debug!(icono = ?nuevo.0, "bandeja");
        self.pintado = Some(nuevo);
    }

    fn abrir_ventana(&mut self, eventos: &ActiveEventLoop) {
        if let Some(v) = &self.ventana {
            v.al_frente();
            return;
        }
        let p = self.proxy.clone();
        match Ventana::abrir(eventos, move |d| {
            let _ = p.send_event(Evento::Repintar(d));
        }) {
            Ok(v) => {
                self.ventana = Some(v);
                self.aviso = None;
            }
            Err(e) => {
                tracing::error!(error = %e, "no se pudo abrir la configuración");
                self.aviso = Some(format!("No se pudo abrir la configuración: {e}"));
            }
        }
    }

    fn guardar(&mut self) -> Result<(), String> {
        self.ajustes.guardar(&self.carpeta).map_err(|e| {
            tracing::error!(error = %e, "no se pudieron guardar los ajustes");
            format!("no se pudieron guardar los ajustes en esta computadora: {e}")
        })
    }

    /// Cierra la ventana enviando antes lo que se estaba editando.
    fn cerrar_ventana(&mut self, eventos: &ActiveEventLoop) {
        self.ventana = None;
        for a in self.formulario.cerrar(&self.vista) {
            self.accion(eventos, a);
        }
    }

    fn cambiar_inicio(&mut self, activar: bool) {
        if let Err(e) = inicio_auto::cambiar(activar) {
            tracing::error!(error = %e, "no se pudo cambiar el inicio automático");
        }
        // La marca refleja lo que quedó en el sistema, no lo que se pidió.
        self.inicio_auto = inicio_auto::activado();
        self.pintado = None;
    }

    fn preferir(&mut self, p: Preferencias) {
        let antes = std::mem::replace(&mut self.ajustes.preferencias, p);
        let _ = self.guardar(); // ya quedó en el registro
        if p.avisar && !antes.avisar {
            notificacion::preparar();
        }
        if p.actualizar != antes.actualizar {
            let _ = self
                .actualizador
                .send(actualizador::Orden::Automatico(p.actualizar));
        }
    }

    /// Sale para instalar la versión preparada. Al terminar el bucle, `main` la aplica.
    fn actualizar(&mut self, eventos: &ActiveEventLoop) {
        let Some(p) = &self.preparada else { return };
        self.ajustes.instalando = Some(p.version.to_string());
        // Sin poder anotarlo, un fallo al instalar se repetiría en cada arranque.
        if let Err(e) = self.guardar() {
            self.actualizacion = Estado::Error(e);
            self.preparada = None;
            return;
        }
        self.instalar = true;
        eventos.exit();
    }

    /// Instala sola la versión preparada cuando nadie lo nota: sin la ventana abierta y fuera
    /// de una junta, para que la luz no parpadee a media llamada.
    fn actualizar_si_se_puede(&mut self, eventos: &ActiveEventLoop) {
        if self.preparada.is_some()
            && !self.instalar
            && self.ajustes.preferencias.actualizar
            && self.ventana.is_none()
            && self.vista.propio != Disponibilidad::EnJunta
        {
            self.actualizar(eventos);
        }
    }

    fn accion(&mut self, eventos: &ActiveEventLoop, a: Accion) {
        let orden = match a {
            Accion::Buscar => Orden::Buscar,
            Accion::Registrar(r) => Orden::Registrar(r),
            Accion::Nombre(n) => Orden::Nombre(n),
            Accion::Color(campo, c) => Orden::Color(campo, c),
            Accion::InicioAuto(activar) => {
                self.cambiar_inicio(activar);
                self.refrescar_bandeja();
                return;
            }
            Accion::Preferencias(p) => {
                self.preferir(p);
                self.refrescar_bandeja();
                return;
            }
            Accion::BuscarActualizacion => {
                let _ = self.actualizador.send(actualizador::Orden::Revisar);
                return;
            }
            Accion::Actualizar => return self.actualizar(eventos),
        };
        let _ = self.ordenes.send(orden);
    }

    fn aviso(&mut self, a: Aviso) {
        match a {
            Aviso::Vista(v) => {
                let nuevos = self.avisador.comparar(&self.vista, &v, Instant::now());
                if self.ajustes.preferencias.avisar {
                    nuevos.iter().for_each(notificacion::mostrar);
                }
                self.vista = *v;
                self.refrescar_bandeja();
            }
            Aviso::Reubicado(a) => {
                self.ajustes.adoptar(a);
                let _ = self.guardar(); // ya quedó en el registro; se volverá a buscar
            }
            Aviso::Registro(r) => {
                let r = r.and_then(|a| {
                    self.ajustes.adoptar(a);
                    if self.ajustes.preferencias.avisar {
                        notificacion::preparar();
                    }
                    self.guardar().map_err(|e| format!("conectado, pero {e}"))
                });
                self.formulario.registrado(r);
            }
            Aviso::Encontrados(d) => self.formulario.encontrados(d),
            Aviso::Cambio(campo, r) => {
                if let Err(e) = &r {
                    tracing::warn!(?campo, error = %e, "no se guardó un cambio");
                    if self.ventana.is_none() {
                        self.aviso = Some("Un cambio no se guardó; abre Configuración".into());
                        self.refrescar_bandeja();
                    }
                }
                self.formulario.cambio(campo, r);
            }
        }
        if let Some(v) = &self.ventana {
            v.repintar();
        }
    }

    fn despedirse(&mut self) {
        let _ = self.ordenes.send(Orden::Salir);
        if let Some(h) = self.hilo_red.take() {
            let fin = Instant::now() + LIMITE_DESPEDIDA;
            while !h.is_finished() && Instant::now() < fin {
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

impl ApplicationHandler<Evento> for App {
    fn new_events(&mut self, eventos: &ActiveEventLoop, causa: StartCause) {
        match causa {
            StartCause::Init => {
                eventos.set_control_flow(ControlFlow::Wait);
                // En macOS la bandeja solo se puede crear con el bucle de eventos en marcha.
                match TrayIconBuilder::new().build() {
                    Ok(b) => self.bandeja = Some(b),
                    Err(e) => tracing::error!(error = %e, "no hay bandeja del sistema"),
                }
                if self.ajustes.dispositivo.is_none() {
                    self.abrir_ventana(eventos); // el permiso para avisar, después de registrarse
                } else if self.ajustes.preferencias.avisar {
                    notificacion::preparar();
                }
                self.refrescar_bandeja();
            }
            StartCause::ResumeTimeReached { .. } => {
                if let Some(v) = &mut self.ventana {
                    v.repintar_en = None;
                    v.repintar();
                }
            }
            _ => {}
        }
    }

    fn resumed(&mut self, _: &ActiveEventLoop) {}

    fn user_event(&mut self, eventos: &ActiveEventLoop, e: Evento) {
        match e {
            Evento::Red(a) => {
                self.aviso(a);
                self.actualizar_si_se_puede(eventos);
            }
            Evento::Actualizacion(a) => {
                self.actualizacion = match a {
                    actualizador::Aviso::Estado(e) => e,
                    actualizador::Aviso::Lista(p) => {
                        let lista = Estado::Lista(p.version);
                        self.preparada = Some(p);
                        lista
                    }
                };
                self.actualizar_si_se_puede(eventos);
                self.refrescar_bandeja();
                if let Some(v) = &self.ventana {
                    v.repintar();
                }
            }
            Evento::Menu(m) => match m.id.as_ref() {
                menu::ID_CONFIGURAR => {
                    self.abrir_ventana(eventos);
                    self.refrescar_bandeja();
                }
                menu::ID_INICIO => {
                    self.cambiar_inicio(!self.inicio_auto);
                    self.refrescar_bandeja();
                }
                menu::ID_AVISAR => {
                    let p = self.ajustes.preferencias;
                    self.preferir(Preferencias {
                        avisar: !p.avisar,
                        ..p
                    });
                    self.pintado = None; // el sistema ya cambió la marca por su cuenta
                    self.refrescar_bandeja();
                }
                menu::ID_ACTUALIZAR => self.actualizar(eventos),
                menu::ID_SALIR => eventos.exit(),
                _ => {}
            },
            Evento::Repintar(d) => {
                if let Some(v) = &mut self.ventana {
                    let cuando = Instant::now().checked_add(d);
                    v.repintar_en = match (v.repintar_en, cuando) {
                        (Some(a), Some(b)) => Some(a.min(b)),
                        (a, b) => a.or(b),
                    };
                }
            }
        }
    }

    fn window_event(&mut self, eventos: &ActiveEventLoop, id: WindowId, e: WindowEvent) {
        let Some(v) = self.ventana.as_mut().filter(|v| v.id() == id) else {
            return;
        };
        match e {
            WindowEvent::CloseRequested => {
                self.cerrar_ventana(eventos);
                self.actualizar_si_se_puede(eventos);
            }
            WindowEvent::RedrawRequested => {
                let local = Local {
                    inicio_auto: self.inicio_auto,
                    preferencias: self.ajustes.preferencias,
                    actualizacion: &self.actualizacion,
                    dispositivo: self.ajustes.dispositivo.as_ref(),
                };
                for a in v.pintar(&mut self.formulario, &self.vista, &local) {
                    self.accion(eventos, a);
                }
            }
            e => v.evento(&e),
        }
    }

    fn about_to_wait(&mut self, eventos: &ActiveEventLoop) {
        // Cambiar de tema o de fondo de pantalla despierta el bucle de eventos: es el momento de
        // comprobarlo, sin un temporizador.
        if let (Some(b), Some(((_, antes), _))) = (&self.bandeja, &self.pintado)
            && tema::fondo(b) != *antes
        {
            self.refrescar_bandeja();
        }
        // Con la ventana cerrada no hay nada programado: el proceso duerme.
        eventos.set_control_flow(match self.ventana.as_ref().and_then(|v| v.repintar_en) {
            Some(t) => ControlFlow::WaitUntil(t),
            None => ControlFlow::Wait,
        });
    }

    fn exiting(&mut self, eventos: &ActiveEventLoop) {
        self.cerrar_ventana(eventos);
        self.bandeja = None;
        self.despedirse();
    }
}
