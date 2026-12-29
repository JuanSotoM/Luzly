//! Sustituir el programa instalado por una versión nueva, con el paquete de cada sistema.
//!
//! Tres pasos: [`Destino::detectar`] comprueba que esta copia se instaló con su paquete,
//! [`Destino::preparar`] deja todo listo sin tocarla, y [`Preparada::aplicar`] la cambia y abre
//! la nueva. Si algo falla, se vuelve a abrir la que había.
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::actualizador::Version;

pub use sistema::Destino;

/// Una versión lista para sustituir a la actual.
pub struct Preparada {
    pub version: Version,
    destino: Destino,
    /// macOS: el `.app` nuevo. Windows: el instalador. Linux: la carpeta con `instalar.sh`.
    origen: PathBuf,
}

impl Preparada {
    /// Hay que llamarla con la aplicación ya cerrada y el candado de instancia única suelto. En
    /// Linux no vuelve: el proceso pasa a ser el de la versión nueva.
    pub fn aplicar(self) {
        let r = self.destino.instalar(&self.origen);
        match &r {
            Ok(()) => tracing::info!(version = %self.version, "actualización instalada"),
            Err(error) => {
                tracing::error!(version = %self.version, %error, "no se pudo actualizar; sigue la versión anterior");
            }
        }
        if let Err(error) = self.destino.abrir() {
            tracing::error!(%error, "no se pudo volver a abrir la aplicación");
        }
    }
}

/// Ejecuta y devuelve lo que escribió, o un error que diga qué falló.
fn ejecutar(c: &mut Command) -> Result<String, String> {
    let nombre = c.get_program().to_string_lossy().into_owned();
    let s = c.output().map_err(|e| format!("{nombre}: {e}"))?;
    if s.status.success() {
        return Ok(String::from_utf8_lossy(&s.stdout).trim().to_owned());
    }
    let error = String::from_utf8_lossy(&s.stderr).trim().to_owned();
    Err(format!("{nombre} terminó con {}: {error}", s.status))
}

/// Arranca el programa nuevo solo para preguntarle quién es: comprueba a la vez que sea el
/// esperado y que funcione en este equipo.
#[cfg(unix)]
fn comprobar(programa: &Path, v: Version) -> Result<(), String> {
    let dice = ejecutar(Command::new(programa).arg("--version"))?;
    if dice == format!("luzly {v}") {
        Ok(())
    } else {
        Err(format!(
            "se esperaba la versión {v} y el paquete trae «{dice}»"
        ))
    }
}

fn este_programa() -> Result<PathBuf, String> {
    std::env::current_exe().map_err(|e| e.to_string())
}

#[cfg(target_os = "macos")]
mod sistema {
    use std::fs;

    use super::*;

    /// El `.app` que se está ejecutando.
    pub struct Destino {
        app: PathBuf,
    }

    /// Desmonta la imagen pase lo que pase.
    struct Montada(PathBuf);

    impl Drop for Montada {
        fn drop(&mut self) {
            let r = ejecutar(
                Command::new("/usr/bin/hdiutil")
                    .args(["detach", "-force", "-quiet"])
                    .arg(&self.0),
            );
            if let Err(error) = r {
                tracing::warn!(%error, "no se pudo desmontar la imagen");
            }
        }
    }

    pub(super) fn paquete(exe: &Path) -> Result<PathBuf, String> {
        let app = exe
            .ancestors()
            .nth(3)
            .filter(|a| a.extension().is_some_and(|e| e == "app"))
            .ok_or("esta copia no se instaló desde el .dmg")?;
        let ruta = app.to_string_lossy();
        // Abierta desde la imagen, o desde Descargas sin moverla: macOS la ejecuta en una
        // copia de solo lectura.
        if ruta.starts_with("/Volumes/") || ruta.contains("/AppTranslocation/") {
            return Err("arrastra Luzly a la carpeta Aplicaciones para poder actualizarla".into());
        }
        Ok(app.to_owned())
    }

    impl Destino {
        pub fn detectar() -> Result<Self, String> {
            Ok(Self {
                app: paquete(&este_programa()?)?,
            })
        }

        #[cfg(test)]
        pub(super) fn en(app: PathBuf) -> Self {
            Self { app }
        }

        /// Junto a la aplicación, para que el cambio sea solo renombrar.
        fn junto(&self, nombre: &str) -> PathBuf {
            self.app.with_file_name(nombre)
        }

        fn nueva(&self) -> PathBuf {
            self.junto(".luzly-nueva.app")
        }

        fn anterior(&self) -> PathBuf {
            self.junto(".luzly-anterior.app")
        }

        /// Restos de un intento anterior.
        pub fn limpiar(&self) {
            for r in [self.nueva(), self.anterior()] {
                let _ = fs::remove_dir_all(r);
            }
        }

        pub fn preparar(self, dmg: &Path, version: Version) -> Result<Preparada, String> {
            let punto = dmg.with_extension("montada");
            fs::create_dir_all(&punto).map_err(|e| e.to_string())?;
            ejecutar(
                Command::new("/usr/bin/hdiutil")
                    .args([
                        "attach",
                        "-nobrowse",
                        "-readonly",
                        "-noautoopen",
                        "-quiet",
                        "-mountpoint",
                    ])
                    .arg(&punto)
                    .arg(dmg),
            )?;
            let montada = Montada(punto);
            let nueva = self.nueva();
            ejecutar(
                Command::new("/usr/bin/ditto")
                    .arg(montada.0.join("Luzly.app"))
                    .arg(&nueva),
            )
            .map_err(|e| format!("no se puede escribir junto a {}: {e}", self.app.display()))?;
            drop(montada);
            ejecutar(
                Command::new("/usr/bin/codesign")
                    .args(["--verify", "--deep", "--strict"])
                    .arg(&nueva),
            )?;
            comprobar(&nueva.join("Contents/MacOS/luzly"), version)?;
            Ok(Preparada {
                version,
                destino: self,
                origen: nueva,
            })
        }

        pub(super) fn instalar(&self, nueva: &Path) -> Result<(), String> {
            let anterior = self.anterior();
            let _ = fs::remove_dir_all(&anterior);
            fs::rename(&self.app, &anterior).map_err(|e| e.to_string())?;
            if let Err(e) = fs::rename(nueva, &self.app) {
                // Dejar las cosas como estaban.
                fs::rename(&anterior, &self.app).map_err(|e| format!("{e} (al restaurar)"))?;
                return Err(e.to_string());
            }
            let _ = fs::remove_dir_all(anterior);
            Ok(())
        }

        pub(super) fn abrir(&self) -> Result<(), String> {
            let mut c = Command::new("/usr/bin/open");
            // `-n`: para macOS este proceso todavía es Luzly y se limitaría a activarlo.
            c.arg("-n").arg(&self.app);
            // `open` no hereda el entorno.
            for v in ["LUZLY_DIR", "LUZLY_DEPURAR"] {
                if let Ok(x) = std::env::var(v) {
                    c.arg("--env").arg(format!("{v}={x}"));
                }
            }
            ejecutar(&mut c).map(drop)
        }
    }
}

#[cfg(windows)]
mod sistema {
    use std::fs;

    use super::*;

    /// La carpeta donde lo dejó el instalador.
    pub struct Destino {
        exe: PathBuf,
    }

    impl Destino {
        pub fn detectar() -> Result<Self, String> {
            let exe = este_programa()?;
            // Inno Setup deja su desinstalador junto al programa.
            if exe.with_file_name("unins000.exe").exists() {
                Ok(Self { exe })
            } else {
                Err("esta copia no se instaló con el instalador".into())
            }
        }

        #[cfg(test)]
        pub(super) fn en(exe: PathBuf) -> Self {
            Self { exe }
        }

        fn anterior(&self) -> PathBuf {
            self.exe.with_file_name("luzly.anterior.exe")
        }

        /// El programa anterior no se puede borrar mientras se ejecuta: lo borra el nuevo.
        pub fn limpiar(&self) {
            let _ = fs::remove_file(self.anterior());
        }

        pub fn preparar(self, instalador: &Path, version: Version) -> Result<Preparada, String> {
            Ok(Preparada {
                version,
                destino: self,
                origen: instalador.to_owned(),
            })
        }

        /// Windows deja renombrar un programa en marcha, pero no sustituirlo. Así el instalador
        /// encuentra el sitio libre y este proceso puede esperar a ver cómo termina.
        pub(super) fn instalar(&self, instalador: &Path) -> Result<(), String> {
            let anterior = self.anterior();
            let _ = fs::remove_file(&anterior);
            fs::rename(&self.exe, &anterior).map_err(|e| e.to_string())?;
            let r = ejecutar(
                Command::new(instalador)
                    .args(["/VERYSILENT", "/SUPPRESSMSGBOXES", "/NORESTART"])
                    .arg(format!(
                        "/LOG={}",
                        instalador.with_extension("log").display()
                    )),
            );
            match r {
                Ok(_) if self.exe.exists() => Ok(()),
                r => {
                    let _ = fs::remove_file(&self.exe);
                    fs::rename(&anterior, &self.exe).map_err(|e| format!("{e} (al restaurar)"))?;
                    Err(r
                        .err()
                        .unwrap_or("el instalador no dejó el programa".into()))
                }
            }
        }

        pub(super) fn abrir(&self) -> Result<(), String> {
            let r = Command::new(&self.exe).spawn();
            r.map(drop).map_err(|e| e.to_string())
        }
    }
}

#[cfg(target_os = "linux")]
mod sistema {
    use super::*;

    /// Donde lo deja `instalar.sh`.
    pub struct Destino {
        exe: PathBuf,
    }

    impl Destino {
        pub fn detectar() -> Result<Self, String> {
            let casa = std::env::var_os("HOME").ok_or("falta HOME")?;
            let exe = Path::new(&casa).join(".local/bin/luzly");
            let instalado = exe.canonicalize().map_err(|e| e.to_string());
            if instalado == este_programa()?.canonicalize().map_err(|e| e.to_string()) {
                Ok(Self { exe })
            } else {
                Err("esta copia no se instaló con instalar.sh".into())
            }
        }

        pub fn limpiar(&self) {}

        pub fn preparar(self, paquete: &Path, version: Version) -> Result<Preparada, String> {
            let carpeta = paquete.parent().ok_or("ruta sin carpeta")?;
            ejecutar(
                Command::new("tar")
                    .arg("-xzf")
                    .arg(paquete)
                    .arg("-C")
                    .arg(carpeta),
            )?;
            let origen = carpeta.join(format!("luzly-{version}-linux-{}", std::env::consts::ARCH));
            // También descubre si exige una biblioteca C más nueva que la de este equipo.
            comprobar(&origen.join("luzly"), version)?;
            Ok(Preparada {
                version,
                destino: self,
                origen,
            })
        }

        pub(super) fn instalar(&self, carpeta: &Path) -> Result<(), String> {
            ejecutar(Command::new("sh").arg(carpeta.join("instalar.sh"))).map(drop)
        }

        /// Sustituye a este proceso, para que siga siendo el que abrió la sesión.
        pub(super) fn abrir(&self) -> Result<(), String> {
            use std::os::unix::process::CommandExt as _;
            Err(Command::new(&self.exe).exec().to_string())
        }
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::sistema::paquete;
    use std::path::Path;

    #[test]
    fn solo_se_actualiza_un_app_instalado() {
        let p = |r: &str| paquete(Path::new(r));
        assert_eq!(
            p("/Applications/Luzly.app/Contents/MacOS/luzly").unwrap(),
            Path::new("/Applications/Luzly.app")
        );
        assert!(p("/x/target/debug/luzly").is_err());
        assert!(p("/Volumes/Luzly/Luzly.app/Contents/MacOS/luzly").is_err());
        assert!(
            p("/private/var/folders/a/T/AppTranslocation/b/d/Luzly.app/Contents/MacOS/luzly")
                .is_err()
        );
    }
}

#[cfg(all(test, any(windows, target_os = "macos")))]
mod pruebas_de_sustitucion {
    use super::*;
    use std::fs;

    /// Una carpeta con el programa instalado, que contiene `vieja`.
    fn instalada(nombre: &str) -> (PathBuf, Destino, PathBuf) {
        let d = std::env::temp_dir().join(format!("luzly-{}-{nombre}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let programa = d.join(if cfg!(windows) {
            "luzly.exe"
        } else {
            "Luzly.app"
        });
        fs::write(&programa, "vieja").unwrap();
        (d, Destino::en(programa.clone()), programa)
    }

    #[test]
    fn si_no_se_puede_instalar_queda_la_anterior() {
        let (d, destino, programa) = instalada("falla");
        // En Windows, un programa que termina con error; en macOS, un paquete que no está.
        let malo = if cfg!(windows) {
            PathBuf::from(r"C:\Windows\System32\where.exe")
        } else {
            d.join("no-existe.app")
        };
        assert!(destino.instalar(&malo).is_err());
        assert_eq!(fs::read_to_string(&programa).unwrap(), "vieja");
        assert_eq!(fs::read_dir(&d).unwrap().count(), 1, "sin restos");
        fs::remove_dir_all(d).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn la_nueva_ocupa_el_lugar_de_la_anterior() {
        let (d, destino, programa) = instalada("cambia");
        let nueva = d.join("nueva.app");
        fs::write(&nueva, "nueva").unwrap();
        destino.instalar(&nueva).unwrap();
        assert_eq!(fs::read_to_string(&programa).unwrap(), "nueva");
        fs::remove_dir_all(d).unwrap();
    }
}
