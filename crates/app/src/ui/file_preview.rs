//! La tarjeta solo edita el nombre que viajará a Discord. La ruta local
//! permanece intacta, incluso al restaurar un envío fallido.
use super::*;

const PREFIX: &str = "SPOILER_";

pub(super) fn split(name: &str) -> (&str, bool) {
    (name.trim_start_matches(PREFIX), name.starts_with(PREFIX))
}

fn renamed(input: &str, spoiler: bool) -> String {
    let prefix = if spoiler { PREFIX } else { "" };
    let mut name = String::from(prefix);
    name.extend(input.trim_start_matches(PREFIX).chars().take(256));
    name
}

pub(super) fn valid(file: &Picked) -> bool {
    let (name, _) = split(&file.name);
    let clean = display_line(name);
    !matches!(clean.as_str(), "" | "." | "..")
        && !name.contains(['<', '>', '|', '?', '*', '/', '\\', ':', '"'])
        && !name.chars().any(char::is_control)
        && file.name.chars().count() <= 255
        && dl_core::rest::upload_filename(&file.name) == display_line(&file.name)
}

pub(super) fn connect(c: &Rc<Controller>) {
    const SETTING: &str = "adjuntos.txt";
    let options = c.window.global::<crate::AttachmentOptions>();
    options.set_enabled(crate::prefs::read(SETTING).as_deref() != Some("0"));
    let window = c.window.as_weak();
    options.on_toggle(move || {
        if let Some(w) = window.upgrade() {
            let options = w.global::<crate::AttachmentOptions>();
            let enabled = !options.get_enabled();
            options.set_enabled(enabled);
            crate::prefs::save(SETTING, if enabled { "1" } else { "0" });
        }
    });
    let weak = Rc::downgrade(c);
    c.window
        .global::<BigFiles>()
        .on_change_file(move |index, text, spoiler| {
            let (Some(c), Ok(i)) = (weak.upgrade(), usize::try_from(index)) else {
                return;
            };
            let model = c.file_chips.borrow();
            let Some(mut chip) = model.row_data(i) else {
                return;
            };
            {
                let mut attached = c.attach.borrow_mut();
                let Some(file) = attached.files.get_mut(i) else {
                    return;
                };
                file.name = renamed(&text, spoiler);
                chip.name = split(&file.name).0.into();
                chip.spoiler = spoiler;
            }
            // Se comparte la misma imagen de Slint al escribir cada carácter.
            model.set_row_data(i, chip);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preview_edits_survive_retry_without_changing_the_source() {
        let mut a = Attach::default();
        let path = std::path::PathBuf::from("captura.png");
        a.add(vec![Picked {
            path: path.clone(),
            name: renamed("SPOILER_viaje.png", true),
            size: 20,
            thumb: files::Thumb::of(1, 1, &[255; 4]),
        }])
        .unwrap();
        assert!(a.upload.is_none());
        assert!(a.chips()[0].spoiler);
        assert_eq!(a.chips()[0].name, "viaje.png");
        a.start(1, 2, "").unwrap();
        assert!(a.chips().is_empty());
        assert!(a.upload.as_ref().unwrap().files[0].thumb.is_none());
        a.finish(1, false, Some(2)).unwrap();
        let file = &mut a.files[0];
        assert_eq!(file.path, path);
        assert_eq!(file.name, "SPOILER_viaje.png");
        file.name = renamed(&file.name, false);
        assert_eq!(file.name, "viaje.png");
        assert!(valid(file));
        file.name = renamed("mi  viaje.png", true);
        assert!(valid(file));
        file.name = renamed(&"a".repeat(248), true);
        assert!(!valid(file));
        for bad in ["", "..", "../a", "x:y", "a\nb"] {
            file.name = renamed(bad, true);
            assert!(!valid(file));
        }
        a.remove(0);
        assert!(a.files.is_empty());
    }
}
