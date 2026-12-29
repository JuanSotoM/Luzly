pub mod icono;
pub mod menu;
pub mod ventana;

use crate::actualizador::Estado;
use crate::ajustes::{Dispositivo, Preferencias};

/// Lo que la interfaz muestra de esta computadora, aparte de lo que publica el ESP32.
#[derive(Clone, Copy)]
pub struct Local<'a> {
    pub inicio_auto: bool,
    pub preferencias: Preferencias,
    pub actualizacion: &'a Estado,
    pub dispositivo: Option<&'a Dispositivo>,
}
