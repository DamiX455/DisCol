//! Las cachés del renderizador que se sueltan sin que nada lo note
//! (`trim_caches`, en `vendor/i-slint-renderer-software`).

use std::rc::Rc;

use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType, Rgb565Pixel};
use slint::platform::{Platform, WindowAdapter};

slint::slint! {
    #[edition = "1.19"]
    export component Probe inherits Window {
        width: 300px;
        height: 60px;
        in property <string> name: "Ana";
        out property <length> measured: t.preferred-width;
        VerticalLayout {
            HorizontalLayout { alignment: start; t := Text { text: root.name; } }
            Text { text: "otra línea"; }
        }
    }
}

struct Fake(Rc<MinimalSoftwareWindow>);
impl Platform for Fake {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.0.clone())
    }
}

fn pixels(w: &MinimalSoftwareWindow) -> Vec<Rgb565Pixel> {
    let mut buffer = vec![Rgb565Pixel(0); 300 * 60];
    w.request_redraw();
    assert!(w.draw_if_needed(|r| {
        r.render(&mut buffer, 300);
    }));
    buffer
}

fn trim(w: &MinimalSoftwareWindow, rest: bool) {
    w.request_redraw();
    assert!(w.draw_if_needed(|r| r.trim_caches(rest)));
}

#[test]
fn a_trimmed_text_still_changes_its_layout() {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(Fake(window.clone()))).unwrap();
    let ui = Probe::new().unwrap();
    ui.show().unwrap();
    window.set_size(slint::PhysicalSize::new(300, 60));
    let before = pixels(&window);
    let short = ui.get_measured();
    assert!(short > 0.0);

    for rest in [false, true] {
        trim(&window, rest);
        assert!(pixels(&window) == before, "se ve igual tras soltarlas");
    }

    trim(&window, true);
    ui.set_name("Un nombre bastante más largo".into());
    assert!(
        ui.get_measured() > short * 2.0,
        "el diseño se entera de un texto que cambia después: {} y {short}",
        ui.get_measured()
    );
    assert!(pixels(&window) != before);
}
