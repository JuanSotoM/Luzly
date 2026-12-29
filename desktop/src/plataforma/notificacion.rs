//! Notificaciones del sistema: Centro de notificaciones en macOS, *toast* en Windows y
//! `org.freedesktop.Notifications` en Linux. Un fallo se anota en el registro y nada más: la
//! luz y el menú siguen diciendo lo mismo.
use crate::avisos::Notificacion;

pub use sistema::{mostrar, preparar};

#[cfg(target_os = "macos")]
mod sistema {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU32, Ordering};

    use block2::{DynBlock, RcBlock};
    use objc2::rc::Retained;
    use objc2::runtime::{Bool, NSObject, ProtocolObject};
    use objc2::{AnyThread, define_class, msg_send};
    use objc2_foundation::{NSBundle, NSError, NSObjectProtocol, NSString};
    use objc2_user_notifications::{
        UNAuthorizationOptions, UNMutableNotificationContent, UNNotification,
        UNNotificationPresentationOptions, UNNotificationRequest, UNUserNotificationCenter,
        UNUserNotificationCenterDelegate,
    };

    use super::Notificacion;

    define_class!(
        // SAFETY: NSObject no impone requisitos a sus subclases y `Delegado` no tiene estado.
        #[unsafe(super(NSObject))]
        #[name = "LuzlyDelegadoNotificaciones"]
        struct Delegado;

        // SAFETY: `NSObjectProtocol` no exige nada más.
        unsafe impl NSObjectProtocol for Delegado {}

        // SAFETY: la firma es la del protocolo.
        unsafe impl UNUserNotificationCenterDelegate for Delegado {
            /// Sin esto, macOS calla los avisos mientras la ventana de Luzly está al frente.
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn al_presentar(
                &self,
                _: &UNUserNotificationCenter,
                _: &UNNotification,
                responder: &DynBlock<dyn Fn(UNNotificationPresentationOptions)>,
            ) {
                responder.call((UNNotificationPresentationOptions::Banner
                    | UNNotificationPresentationOptions::List,));
            }
        }
    );

    /// `None` fuera de un paquete `.app` (por ejemplo, con `cargo run`): ahí macOS no admite
    /// notificaciones y pedir el centro termina el proceso.
    fn centro() -> Option<Retained<UNUserNotificationCenter>> {
        NSBundle::mainBundle().bundleIdentifier()?;
        Some(UNUserNotificationCenter::currentNotificationCenter())
    }

    /// Pide permiso. macOS solo pregunta la primera vez.
    pub fn preparar() {
        static DELEGADO: OnceLock<Retained<Delegado>> = OnceLock::new();
        let Some(c) = centro() else {
            tracing::info!("sin notificaciones: no se ejecuta desde un paquete .app");
            return;
        };
        // El centro no retiene a su delegado: vive en la variable estática.
        let d = DELEGADO.get_or_init(|| {
            // SAFETY: `init` de NSObject, sobre un objeto recién reservado.
            unsafe { msg_send![Delegado::alloc(), init] }
        });
        c.setDelegate(Some(ProtocolObject::from_ref(&**d)));
        let listo = RcBlock::new(|permitido: Bool, e: *mut NSError| {
            // SAFETY: el sistema pasa un error válido o nulo.
            let error = unsafe { e.as_ref() }.map(|e| e.localizedDescription().to_string());
            tracing::info!(permitido = permitido.as_bool(), ?error, "notificaciones");
        });
        c.requestAuthorizationWithOptions_completionHandler(UNAuthorizationOptions::Alert, &listo);
    }

    pub fn mostrar(n: &Notificacion) {
        static CUENTA: AtomicU32 = AtomicU32::new(0);
        let Some(c) = centro() else { return };
        let contenido = UNMutableNotificationContent::new();
        contenido.setTitle(&NSString::from_str(&n.titulo));
        contenido.setBody(&NSString::from_str(&n.cuerpo));
        let id = format!("junta-{}", CUENTA.fetch_add(1, Ordering::Relaxed));
        let solicitud = UNNotificationRequest::requestWithIdentifier_content_trigger(
            &NSString::from_str(&id),
            &contenido,
            None,
        );
        let listo = RcBlock::new(|e: *mut NSError| {
            // SAFETY: el sistema pasa un error válido o nulo.
            match unsafe { e.as_ref() } {
                Some(e) => {
                    tracing::warn!(error = %e.localizedDescription(), "no se pudo notificar")
                }
                None => tracing::debug!("macOS aceptó el aviso"),
            }
        });
        c.addNotificationRequest_withCompletionHandler(&solicitud, Some(&listo));
    }
}

#[cfg(windows)]
mod sistema {
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};
    use windows::core::HSTRING;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CURRENT_USER, REG_SZ, RegSetKeyValueW};

    use super::Notificacion;

    /// Identidad ante Windows. El instalador borra su clave al desinstalar (`luzly.iss`).
    pub(super) const ID: &str = "Tecsom.Luzly";

    fn utf16(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn escribir(nombre: &str, valor: &str) {
        let ruta = utf16(&format!(r"Software\Classes\AppUserModelId\{ID}"));
        let (nombre_w, valor) = (utf16(nombre), utf16(valor));
        // SAFETY: cadenas terminadas en NUL y tamaño en bytes del valor, incluido el NUL.
        let r = unsafe {
            RegSetKeyValueW(
                HKEY_CURRENT_USER,
                ruta.as_ptr(),
                nombre_w.as_ptr(),
                REG_SZ,
                valor.as_ptr().cast(),
                (valor.len() * 2) as u32,
            )
        };
        if r != ERROR_SUCCESS {
            tracing::warn!(
                codigo = r,
                nombre,
                "no se pudo registrar la identidad de avisos"
            );
        }
    }

    /// Un programa sin empaquetar tiene que darse a conocer para poder notificar: el nombre y
    /// el icono que salen en el aviso se leen de aquí.
    pub fn preparar() {
        escribir("DisplayName", "Luzly");
        let icono = std::env::current_exe()
            .ok()
            .and_then(|e| Some(e.parent()?.join("luzly.ico")))
            .filter(|i| i.exists());
        if let Some(i) = icono.as_ref().and_then(|i| i.to_str()) {
            escribir("IconUri", i);
        }
    }

    pub(super) fn intentar(n: &Notificacion) -> windows::core::Result<()> {
        let xml = XmlDocument::new()?;
        xml.LoadXml(&HSTRING::from(
            r#"<toast><visual><binding template="ToastGeneric"><text/><text/></binding></visual><audio silent="true"/></toast>"#,
        ))?;
        // Como nodos de texto: un nombre con `<` o `&` no puede alterar el aviso.
        let textos = xml.GetElementsByTagName(&HSTRING::from("text"))?;
        for (i, t) in [&n.titulo, &n.cuerpo].into_iter().enumerate() {
            let nodo = xml.CreateTextNode(&HSTRING::from(t.as_str()))?;
            textos.Item(i as u32)?.AppendChild(&nodo)?;
        }
        ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(ID))?
            .Show(&ToastNotification::CreateToastNotification(&xml)?)
    }

    pub fn mostrar(n: &Notificacion) {
        if let Err(e) = intentar(n) {
            tracing::warn!(error = %e, "no se pudo notificar");
        }
    }
}

#[cfg(target_os = "linux")]
mod sistema {
    use std::collections::HashMap;
    use std::sync::OnceLock;
    use std::sync::mpsc::{Receiver, Sender, channel};

    use zbus::blocking::Connection;
    use zbus::zvariant::Value;

    use super::Notificacion;

    const SERVICIO: &str = "org.freedesktop.Notifications";

    fn enviar(c: &Connection, n: &Notificacion) -> zbus::Result<()> {
        // El nombre de la persona va en el título, que es texto plano; el cuerpo admite marcas.
        let pistas = HashMap::from([("desktop-entry", Value::from("luzly"))]);
        let sin_acciones: [&str; 0] = [];
        c.call_method(
            Some(SERVICIO),
            "/org/freedesktop/Notifications",
            Some(SERVICIO),
            "Notify",
            &(
                "Luzly",
                0u32,
                "luzly",
                n.titulo.as_str(),
                n.cuerpo.as_str(),
                sin_acciones.as_slice(),
                pistas,
                -1i32,
            ),
        )?;
        Ok(())
    }

    /// Una sola conexión para todos los avisos: GNOME los retira cuando se va quien los envió.
    fn atender(rx: Receiver<Notificacion>) {
        let mut conexion = None;
        for n in rx {
            if conexion.is_none() {
                conexion = Connection::session()
                    .inspect_err(|e| tracing::warn!(error = %e, "sin D-Bus para notificar"))
                    .ok();
            }
            if let Some(c) = &conexion
                && let Err(e) = enviar(c, &n)
            {
                tracing::warn!(error = %e, "no se pudo notificar");
                conexion = None; // quizá se reinició el bus; el próximo aviso abre otra
            }
        }
    }

    pub fn preparar() {}

    /// En su propio hilo: un servicio de notificaciones que no responde no congela el menú.
    pub fn mostrar(n: &Notificacion) {
        static COLA: OnceLock<Sender<Notificacion>> = OnceLock::new();
        let cola = COLA.get_or_init(|| {
            let (tx, rx) = channel();
            let hilo = std::thread::Builder::new().name("avisos".into());
            if let Err(e) = hilo.spawn(move || atender(rx)) {
                tracing::error!(error = %e, "no se pudo iniciar el hilo de avisos");
            }
            tx
        });
        let _ = cola.send(n.clone());
    }
}

/// Con el servicio de notificaciones de verdad. Las lanza CI, donde sí lo hay:
/// `cargo test -- --ignored notificacion`.
#[cfg(all(test, not(target_os = "macos")))]
mod tests {
    use super::*;

    fn aviso() -> Notificacion {
        Notificacion {
            titulo: "Ana <b>& Íñigo</b> entró en junta".into(),
            cuerpo: "Oficina: 1 persona en junta".into(),
        }
    }

    #[cfg(windows)]
    #[test]
    #[ignore = "muestra una notificación"]
    fn windows_la_acepta_con_el_texto_intacto() {
        use windows::UI::Notifications::ToastNotificationManager;
        use windows::core::HSTRING;
        preparar();
        sistema::intentar(&aviso()).unwrap();
        std::thread::sleep(std::time::Duration::from_secs(2));
        let historial = ToastNotificationManager::History().unwrap();
        let avisos = historial
            .GetHistoryWithId(&HSTRING::from(sistema::ID))
            .unwrap();
        assert_eq!(avisos.Size().unwrap(), 1);
        let xml = avisos.GetAt(0).unwrap().Content().unwrap();
        let texto = xml
            .GetElementsByTagName(&HSTRING::from("text"))
            .unwrap()
            .Item(0)
            .unwrap();
        assert_eq!(texto.InnerText().unwrap(), aviso().titulo.as_str());
        historial.ClearWithId(&HSTRING::from(sistema::ID)).unwrap();
    }

    /// Hace de servicio de notificaciones en el D-Bus de la sesión.
    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "necesita un D-Bus de sesión sin servicio de notificaciones"]
    fn linux_la_envia_completa_y_sin_cerrar_la_conexion() {
        use std::collections::HashMap;
        use std::sync::mpsc::{Sender, channel};
        use std::time::Duration;
        use zbus::zvariant::OwnedValue;

        struct Servicio(Sender<(String, String, String)>);

        #[zbus::interface(name = "org.freedesktop.Notifications")]
        impl Servicio {
            #[allow(clippy::too_many_arguments)]
            fn notify(
                &self,
                #[zbus(header)] h: zbus::message::Header<'_>,
                _programa: String,
                _sustituye: u32,
                _icono: String,
                titulo: String,
                cuerpo: String,
                _acciones: Vec<String>,
                pistas: HashMap<String, OwnedValue>,
                _duracion: i32,
            ) -> u32 {
                assert!(pistas.contains_key("desktop-entry"));
                let quien = h.sender().unwrap().to_string();
                self.0.send((quien, titulo, cuerpo)).unwrap();
                1
            }
        }

        let (tx, rx) = channel();
        let _bus = zbus::blocking::connection::Builder::session()
            .unwrap()
            .name("org.freedesktop.Notifications")
            .unwrap()
            .serve_at("/org/freedesktop/Notifications", Servicio(tx))
            .unwrap()
            .build()
            .unwrap();
        let limite = Duration::from_secs(5);
        mostrar(&aviso());
        let (uno, titulo, cuerpo) = rx.recv_timeout(limite).unwrap();
        assert_eq!((titulo, cuerpo), (aviso().titulo, aviso().cuerpo));
        mostrar(&aviso());
        let (dos, ..) = rx.recv_timeout(limite).unwrap();
        assert_eq!(uno, dos, "GNOME retira los avisos de quien se desconecta");
    }
}
