//! Acciones locales del buscador y orden de la barra propia.
use crate::{AppWindow, SystemUi, switcher::fold};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};

fn order(mut code: i32) -> [i32; 7] {
    const DEFAULT: [i32; 7] = [1, 2, 3, 4, 5, 6, 7];
    let mut result = [0; 7];
    for i in (0..7).rev() {
        let n = code % 10;
        if !(1..=7).contains(&n) || result.contains(&n) {
            return DEFAULT;
        }
        result[i] = n;
        code /= 10;
    }
    if code == 0 { result } else { DEFAULT }
}

fn move_module(code: i32, index: i32, delta: i32) -> i32 {
    let mut modules = order(code);
    let dest = index.saturating_add(delta);
    if (0..7).contains(&index) && (0..7).contains(&dest) {
        modules.swap(index as usize, dest as usize);
    }
    modules.iter().fold(0, |n, i| n * 10 + i)
}

// Gramática acotada, sin evaluación de código. Productos antes que sumas.
fn calculate(input: &str) -> Option<String> {
    if input.len() > 96 {
        return None;
    }
    let input = input.trim().trim_start_matches('=').replace(',', ".");
    let mut tail = input.trim();
    let (mut sum, mut product, mut op) = (0.0, 0.0, b'+');
    let mut count = 0;
    loop {
        let sign = usize::from(tail.starts_with(['-', '+']));
        let len = sign
            + tail[sign..]
                .bytes()
                .take_while(|b| b.is_ascii_digit() || *b == b'.')
                .count();
        let n = tail[..len].parse::<f64>().ok()?;
        match op {
            b'+' | b'-' => {
                sum += product;
                product = if op == b'-' { -n } else { n };
            }
            b'*' => product *= n,
            b'/' if n != 0.0 => product /= n,
            _ => return None,
        }
        count += 1;
        tail = tail[len..].trim_start();
        if tail.is_empty() {
            break;
        }
        op = tail.as_bytes()[0];
        tail = tail.get(1..)?.trim_start();
    }
    let result = sum + product;
    (count > 1 && result.is_finite()).then(|| result.to_string().replace('.', ","))
}

fn filter(
    query: &str,
    pages: ModelRc<SharedString>,
    actions: ModelRc<SharedString>,
) -> ModelRc<i32> {
    let mut ids = Vec::new();
    let text = query.trim();
    if !text.is_empty() && text.len() <= 96 {
        let key = fold(text.trim_start_matches('>').trim());
        if !text.starts_with('>') && key.chars().count() < 2 {
            return ModelRc::default();
        }
        for (offset, list) in [(0, pages), (100, actions)] {
            if offset == 0 && text.starts_with('>') {
                continue;
            }
            for (i, label) in list.iter().enumerate() {
                let matches = fold(&label).contains(&key)
                    || (offset == 0 && "ajustes".starts_with(&key))
                    || (offset == 100 && "acciones".starts_with(&key));
                if matches {
                    ids.push(offset + i as i32);
                }
            }
        }
    }
    ModelRc::new(VecModel::from(ids))
}

pub(super) fn connect(w: &AppWindow) {
    let ui = w.global::<SystemUi>();
    ui.on_order(|code| ModelRc::new(VecModel::from(order(code).to_vec())));
    ui.on_move_module(move_module);
    ui.on_calculate(|text| calculate(&text).unwrap_or_default().into());
    ui.on_filter(|text, pages, actions| filter(&text, pages, actions));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn order_never_duplicates_or_loses_a_module() {
        assert_eq!(move_module(1234567, 0, 1), 2134567);
        assert_eq!(move_module(1234567, 6, 1), 1234567);
        assert_eq!(order(2222222), order(1234567));
    }
    #[test]
    fn arithmetic_has_precedence_and_rejects_incomplete_input() {
        assert_eq!(calculate("= -2 + 3,5 * 4 / 2").as_deref(), Some("5"));
        for invalid in ["2", "1/0", "2 +", "2**3", "π + 1", "1 2"] {
            assert_eq!(calculate(invalid), None);
        }
    }
    #[test]
    fn commands_are_distinct_from_pages() {
        let pages = ModelRc::new(VecModel::from(vec![SharedString::from("Audio")]));
        let actions = ModelRc::new(VecModel::from(vec![SharedString::from("Audio")]));
        assert_eq!(
            filter(">audio", pages, actions).iter().collect::<Vec<_>>(),
            [100]
        );
    }
}
