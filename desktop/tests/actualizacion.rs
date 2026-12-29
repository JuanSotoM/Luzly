//! Actualización completa de un programa instalado: busca, descarga, instala y se reabre.
//!
//! Necesita dos versiones empaquetadas, así que no corre con las demás: la prepara y la lanza
//! `empaquetado/probar-actualizacion.sh`.
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use luzly::ajustes::{Ajustes, Dispositivo};
use sha2::{Digest as _, Sha256};

const LIMITE: Duration = Duration::from_secs(60);

fn variable(n: &str) -> String {
    std::env::var(n).unwrap_or_else(|_| panic!("falta {n}"))
}

/// Hace de GitHub y, para que la aplicación no salga a buscar una luz, también de una que
/// acepta la conexión y no contesta.
fn servidor(paquete: PathBuf, version: String) -> String {
    let oyente = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", oyente.local_addr().unwrap());
    let nombre = paquete.file_name().unwrap().to_str().unwrap().to_owned();
    let datos = fs::read(paquete).unwrap();
    let huella: String = Sha256::digest(&datos)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let publicaciones = serde_json::json!([{
        "tag_name": format!("escritorio-v{version}"),
        "draft": false,
        "prerelease": false,
        "assets": [{
            "name": nombre,
            "browser_download_url": format!("{base}/download/{nombre}"),
            "digest": format!("sha256:{huella}"),
        }],
    }])
    .to_string();
    std::thread::spawn(move || {
        for s in oyente.incoming() {
            let (mut s, publicaciones, datos) = (s.unwrap(), publicaciones.clone(), datos.clone());
            std::thread::spawn(move || {
                let mut pedido = [0u8; 4096];
                let n = s.read(&mut pedido).unwrap_or(0);
                let pedido = String::from_utf8_lossy(&pedido[..n]).into_owned();
                let cuerpo = if pedido.starts_with("GET /releases ") {
                    publicaciones.as_bytes()
                } else if pedido.starts_with("GET /download/") {
                    &datos
                } else {
                    return std::thread::sleep(LIMITE);
                };
                let _ = write!(
                    s,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    cuerpo.len()
                );
                let _ = s.write_all(cuerpo);
            });
        }
    });
    base
}

/// Los números de proceso anotados al arrancar `version`.
fn arranques(registro: &str, version: &str) -> Vec<String> {
    registro
        .lines()
        .filter(|l| l.contains(": inicio ") && l.contains(&format!("version=\"{version}\"")))
        .filter_map(|l| Some(l.split("proceso=").nth(1)?.trim().to_owned()))
        .collect()
}

#[test]
#[ignore = "necesita dos versiones empaquetadas: empaquetado/probar-actualizacion.sh"]
fn el_programa_instalado_se_actualiza_solo() {
    let instalado = PathBuf::from(variable("LUZLY_INSTALADO"));
    let (paquete, version) = (variable("LUZLY_PAQUETE"), variable("LUZLY_VERSION_NUEVA"));
    let base = servidor(paquete.into(), version.clone());

    let datos = std::env::temp_dir().join(format!("luzly-actualizacion-{}", std::process::id()));
    fs::create_dir_all(&datos).unwrap();
    let mut a = Ajustes::nuevos().unwrap();
    a.dispositivo = Some(Dispositivo {
        id: "Luz-PRUEBA".into(),
        direccion: base.trim_start_matches("http://").into(),
    });
    a.preferencias.avisar = false; // que la prueba no pida permisos
    a.guardar(&datos).unwrap();

    let mut viejo = Command::new(&instalado)
        .env("LUZLY_DIR", &datos)
        .env("LUZLY_PUBLICACIONES", &base)
        .spawn()
        .unwrap();
    let inicio = Instant::now();
    let registro = || fs::read_to_string(datos.join("registro.log")).unwrap_or_default();
    while arranques(&registro(), &version).is_empty() && inicio.elapsed() < LIMITE {
        std::thread::sleep(Duration::from_millis(200));
    }
    // Margen para ver que se queda abierta y que no vuelve a empezar.
    std::thread::sleep(Duration::from_secs(4));
    let (texto, tardo) = (registro(), inicio.elapsed());
    let nuevos = arranques(&texto, &version);
    for p in &nuevos {
        let mut c = if cfg!(windows) {
            Command::new("taskkill")
        } else {
            Command::new("kill")
        };
        if cfg!(windows) {
            c.args(["/f", "/pid"]);
        }
        let cerrado = c.arg(p).status().unwrap();
        assert!(cerrado.success(), "la versión nueva se cerró sola\n{texto}");
    }
    // En Linux es el mismo proceso, ya cerrado; en los demás ya debía haber terminado.
    if nuevos.is_empty() {
        let _ = viejo.kill();
    }
    let _ = viejo.wait();
    println!("{texto}\nen {tardo:?}");
    assert_eq!(nuevos.len(), 1, "un solo arranque de la versión nueva");
    let dice = Command::new(&instalado).arg("--version").output().unwrap();
    assert_eq!(
        String::from_utf8_lossy(&dice.stdout).trim(),
        format!("luzly {version}")
    );
    let _ = fs::remove_dir_all(datos);
}
