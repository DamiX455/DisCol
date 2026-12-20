//! Una única decisión por evento para todos los Flickable, ListView y ScrollView.
//! Slint 1.19.1 ya suma impulsos de rueda durante 180 ms y termina la simulación
//! al llegar. El renderizador software redondea el destino de cada glifo en
//! coordenadas físicas (draw_text_paragraph). Redondear también el modelo
//! perdería los pasos subpíxel y rompería el anclaje del historial.

use slint::winit_030::winit::{
    dpi::PhysicalPosition,
    event::{MouseScrollDelta, TouchPhase, WindowEvent},
};
use slint::{ComponentHandle, LogicalPosition};

#[derive(Default)]
pub(super) struct Wheel {
    cursor: Option<PhysicalPosition<f64>>,
    native_gesture: Option<bool>,
}

impl Wheel {
    pub(super) fn input(&mut self, app: &crate::AppWindow, event: &WindowEvent) -> bool {
        match event {
            WindowEvent::CursorMoved { position, .. } => self.cursor = Some(*position),
            WindowEvent::CursorLeft { .. } => *self = Self::default(),
            WindowEvent::MouseWheel { delta, phase, .. } => {
                let Some(cursor) = self.cursor else {
                    return false;
                };
                let window = app.window();
                let scale = window.scale_factor();
                let theme = app.global::<crate::Theme>();
                let smooth = theme.get_smooth_scroll() && !theme.get_reduce_motion();
                let Some((dx, dy)) = self.direct(*delta, *phase, scale, smooth) else {
                    return false;
                };
                if dx != 0. || dy != 0. {
                    // PointerScrolled es la ruta pública inmediata, a diferencia
                    // del evento de rueda sin fase que genera winit.
                    window.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
                        position: LogicalPosition::new(
                            cursor.x as f32 / scale,
                            cursor.y as f32 / scale,
                        ),
                        delta_x: dx,
                        delta_y: dy,
                    });
                }
                return true;
            }
            _ => {}
        }
        false
    }

    fn direct(
        &mut self,
        delta: MouseScrollDelta,
        phase: TouchPhase,
        scale: f32,
        smooth: bool,
    ) -> Option<(f32, f32)> {
        // Un gesto con fases debe acabar en el mismo receptor que lo inició.
        if phase == TouchPhase::Started {
            self.native_gesture = Some(smooth);
        }
        let native = self.native_gesture;
        if matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled) {
            self.native_gesture = None;
        }
        if native == Some(true) {
            return None;
        }
        match delta {
            // Windows también expresa los pasos de precisión como fracciones
            // de línea. No les añadimos otra aceleración. 60 es el factor de winit en Slint.
            MouseScrollDelta::LineDelta(x, y) => {
                if native.is_none() && smooth && x.fract() == 0. && y.fract() == 0. {
                    None
                } else {
                    Some((x * 60., y * 60.))
                }
            }
            MouseScrollDelta::PixelDelta(p) => Some((p.x as f32 / scale, p.y as f32 / scale)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use MouseScrollDelta::{LineDelta, PixelDelta};
    use TouchPhase::{Ended, Moved, Started};

    slint::slint! {
        #[edition = "1.19"]
        export component ScrollProbe inherits Window {
            width: 200px;
            height: 100px;
            out property <length> offset: view.content-y;
            view := Flickable {
                content-height: 1000px;
                Rectangle { height: 1000px; }
            }
        }
    }

    #[test]
    fn native_wheel_moves_in_frames_and_settles() {
        use i_slint_backend_testing::testing_backend::mock_elapsed_time;
        use i_slint_core::input::{BackendMouseEvent, TouchPhase};
        use i_slint_core::lengths::LogicalPoint;
        use i_slint_core::platform::InternalEvent;

        i_slint_backend_testing::init_no_event_loop();
        let probe = ScrollProbe::new().unwrap();
        probe.show().unwrap();
        mock_elapsed_time(16);
        probe
            .window()
            .dispatch_event(slint::platform::WindowEvent::internal(
                InternalEvent::Mouse(BackendMouseEvent::Wheel {
                    position: LogicalPoint::new(50., 50.),
                    delta_x: 0.,
                    delta_y: -60.,
                    phase: TouchPhase::Moved,
                }),
            ));
        mock_elapsed_time(48);
        assert!(probe.get_offset() < 0. && probe.get_offset() > -60.);
        mock_elapsed_time(192);
        let end = probe.get_offset();
        assert!((end + 60.).abs() < 0.1);
        mock_elapsed_time(320);
        assert_eq!(probe.get_offset(), end);
    }

    #[test]
    fn only_whole_notches_request_inertia() {
        let mut wheel = Wheel::default();
        let notch = LineDelta(0., -1.);
        assert_eq!(wheel.direct(notch, Moved, 1.25, true), None);
        assert_eq!(wheel.direct(notch, Moved, 1.25, false), Some((0., -60.)));
        assert_eq!(
            wheel.direct(LineDelta(0.25, 0.), Moved, 1., true),
            Some((15., 0.))
        );
    }

    #[test]
    fn no_second_inertia_for_trackpad_at_fractional_dpi() {
        let mut wheel = Wheel::default();
        let step = PixelDelta(PhysicalPosition::new(1.25, -2.5));
        assert_eq!(wheel.direct(step, Moved, 1.25, true), Some((1., -2.)));
        assert_eq!(wheel.direct(step, Started, 1.25, true), None);
        assert_eq!(wheel.direct(step, Moved, 1.25, true), None);
        assert_eq!(wheel.direct(step, Ended, 1.25, false), None);
        assert_eq!(wheel.direct(step, Moved, 1.25, false), Some((1., -2.)));
    }
}
