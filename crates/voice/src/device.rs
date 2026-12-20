//! Control de los flujos de audio. El dueño de la llamada sondea los avisos
//! sin bloquear y mantiene el otro flujo activo si se pierde un dispositivo.

use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceLost {
    Input,
    Output,
}

impl fmt::Display for DeviceLost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Input => "Se perdió el micrófono. Puedes seguir escuchando la llamada.",
            Self::Output => "Se perdió el dispositivo de salida de audio.",
        })
    }
}

pub trait AudioIo {
    fn open_input(&mut self) -> Result<(), DeviceLost>;
    fn close_input(&mut self);
    fn open_output(&mut self) -> Result<(), DeviceLost>;
    fn close_output(&mut self);
    /// Devuelve una vez cada aviso pendiente, sin esperar al dispositivo.
    fn poll_lost(&mut self) -> Option<DeviceLost>;
}

#[derive(Default)]
pub struct FakeAudio {
    input: bool,
    output: bool,
    lost_input: bool,
    lost_output: bool,
}

impl FakeAudio {
    pub fn input_open(&self) -> bool {
        self.input
    }

    pub fn output_open(&self) -> bool {
        self.output
    }

    pub fn lose(&mut self, device: DeviceLost) {
        match device {
            DeviceLost::Input => self.lost_input |= std::mem::take(&mut self.input),
            DeviceLost::Output => self.lost_output |= std::mem::take(&mut self.output),
        }
    }
}

impl AudioIo for FakeAudio {
    fn open_input(&mut self) -> Result<(), DeviceLost> {
        self.input = true;
        Ok(())
    }

    fn close_input(&mut self) {
        self.input = false;
    }

    fn open_output(&mut self) -> Result<(), DeviceLost> {
        self.output = true;
        Ok(())
    }

    fn close_output(&mut self) {
        self.output = false;
    }

    fn poll_lost(&mut self) -> Option<DeviceLost> {
        if std::mem::take(&mut self.lost_input) {
            Some(DeviceLost::Input)
        } else if std::mem::take(&mut self.lost_output) {
            Some(DeviceLost::Output)
        } else {
            None
        }
    }
}
