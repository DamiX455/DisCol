//! Comparación local. Se descarta la huella cuando ya no queda la imagen.
use super::*;
use crate::bridge::Pixels;
use std::collections::HashMap;

thread_local! {
 static PHOTOS: RefCell<HashMap<u64,(ImageKey,u64)>> = RefCell::new(HashMap::new());
}
pub(in crate::ui) fn clear() {
    PHOTOS.with_borrow_mut(|m| *m = HashMap::new());
}
// Conserva caracteres no latinos para evitar que dos nombres distintos
// se reduzcan al mismo sufijo numérico.
fn normalized(s: &str) -> Vec<char> {
    s.chars()
        .take(96)
        .flat_map(char::to_lowercase)
        .filter(|c| c.is_alphanumeric())
        .map(|c| match c {
            '！'..='～' => char::from_u32(c as u32 - 0xfee0).unwrap_or(c),
            _ => c,
        })
        .map(|c| match c {
            'а' | 'α' | 'á' | 'à' => 'a',
            'в' | 'β' => 'b',
            'с' | 'ϲ' => 'c',
            'е' | 'ε' | 'é' => 'e',
            'і' | 'ι' | 'í' | '1' | 'l' => 'i',
            'ј' => 'j',
            'κ' | 'к' => 'k',
            'м' => 'm',
            'н' => 'h',
            'о' | 'ο' | '0' | 'ó' => 'o',
            'р' | 'ρ' => 'p',
            'ѕ' => 's',
            'т' | 'τ' => 't',
            'υ' | 'ú' => 'u',
            'х' | 'χ' => 'x',
            'у' => 'y',
            'ν' => 'v',
            _ => c,
        })
        .collect()
}
fn similar(a: &[char], b: &[char]) -> bool {
    let (a, b) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    if a == b {
        return a.len() >= 5;
    }
    if a.len() < 9 || b.len() - a.len() > 1 {
        return false;
    }
    let i = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    if a.len() != b.len() {
        return a[i..] == b[i + 1..];
    }
    a[i + 1..] == b[i + 1..]
        || (i + 1 < a.len() && a[i] == b[i + 1] && a[i + 1] == b[i] && a[i + 2..] == b[i + 2..])
}

// dHash horizontal sobre 9 × 8 muestras. Ignora siluetas planas.
fn hash(w: usize, h: usize, bytes: &[u8], step: usize) -> Option<u64> {
    if w < 9 || h < 8 || bytes.len() != w * h * step {
        return None;
    }
    let mut bits = 0u64;
    for y in 0..8 {
        let light = |x: usize| {
            let i = (((2 * y + 1) * h / 16) * w + (2 * x + 1) * w / 18) * step;
            let c = &bytes[i..];
            (3 * c[0] as i32 + 6 * c[1] as i32 + c[2] as i32)
                * if step == 4 { c[3] as i32 } else { 255 }
        };
        for x in 0..8 {
            bits = (bits << 1) | u64::from(light(x) > light(x + 1));
        }
    }
    (12..=52).contains(&bits.count_ones()).then_some(bits)
}
pub(in crate::ui) fn remember_avatar(key: &ImageKey, p: &Pixels) {
    let (ImageKey::Avatar(id, ..) | ImageKey::ListAvatar(id, ..) | ImageKey::VoiceAvatar(id, ..)) =
        key
    else {
        return;
    };
    if !guard::detect() {
        return;
    }
    let step = if matches!(p, Pixels::Rgb(_)) { 3 } else { 4 };
    let bits = hash(p.width() as usize, p.height() as usize, p.as_bytes(), step);
    PHOTOS.with_borrow_mut(|m| {
        m.remove(id);
        if let Some(bits) = bits {
            if m.len() >= 384
                && let Some(old) = m.keys().next().copied()
            {
                m.remove(&old);
            }
            m.insert(*id, (key.clone(), bits));
        }
    });
}
fn photo(c: &Controller, id: u64, avatar: Option<&str>) -> Option<u64> {
    PHOTOS.with_borrow(|m| {
        let (key, bits) = m.get(&id)?;
        let current = match key {
            ImageKey::Avatar(_, h, _)
            | ImageKey::ListAvatar(_, h, _)
            | ImageKey::VoiceAvatar(_, h, _) => h.as_str(),
            _ => return None,
        };
        (current == avatar? && c.images.borrow().contains(key)).then_some(*bits)
    })
}
fn same_photo(a: Option<u64>, b: Option<u64>) -> bool {
    a.zip(b).is_some_and(|(x, y)| (x ^ y).count_ones() <= 3)
}
pub(in crate::ui) fn warning(
    c: &Controller,
    id: u64,
    name: &str,
    user: &str,
    avatar: Option<&str>,
) -> bool {
    if !guard::check_identity(id) {
        return false;
    }
    let store = lock(&c.store);
    if store.me().id == id || store.relations().kind(id) == Some(RelKind::Friend) {
        return false;
    }
    let names = [normalized(name), normalized(user)];
    let pic = photo(c, id, avatar);
    store
        .relations()
        .all()
        .iter()
        .filter(|r| r.kind == RelKind::Friend)
        .any(|r| {
            [r.name(), r.username.as_str()].iter().any(|s| {
                let friend = normalized(s);
                names.iter().any(|n| similar(n, &friend))
            }) || (pic.is_some() && same_photo(pic, photo(c, r.id, r.avatar().as_deref())))
        })
}
pub(in crate::ui) fn dm_warning(c: &Controller) {
    let g = c.window.global::<Privacy>();
    let open = c.state.borrow().open;
    let person = open.and_then(|id| {
        let s = lock(&c.store);
        let dm = s.dm(id)?;
        if dm.kind != ChannelKind::Dm {
            return None;
        }
        dm.recipients().first().cloned()
    });
    g.set_dm_warning(
        person
            .is_some_and(|p| warning(c, p.id, p.display_name(), &p.username, p.avatar.as_deref())),
    );
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn imitations() {
        for (a, b) in [
            ("maR.i_a", "mаria"),
            ("Alexandra", "Alexanrda"),
            ("francisco", "francisc0"),
            ("ｍａｒｉａ", "maria"),
            ("maravilla", "maravillaa"),
            ("estrellada", "estrellaxa"),
        ] {
            assert!(similar(&normalized(a), &normalized(b)), "{a}/{b}");
        }
    }
    #[test]
    fn false_positives() {
        let names = [
            "Ana",
            "Aná",
            "Sol",
            "Sal",
            "Leo",
            "Teo",
            "Mario",
            "Maria",
            "Lucas",
            "Lucia",
            "Marcos",
            "Marco",
            "Carola",
            "Carolina",
            "Andres",
            "Andrea",
            "Estela",
            "Estrella",
            "Natalia",
            "Natalie",
            "Cristina",
            "Cristian",
            "Roberto",
            "Roberta",
            "Pablo",
            "Paula",
            "Rivera",
            "Rivero",
            "Fabian",
            "Fabio",
            "Celeste",
            "Celestina",
            "Alexandra",
            "Alejandra",
            "Alejandro",
            "Sebastiana",
            "Sebastiano",
            "Constantino",
            "Valentina",
            "Valentino",
        ];
        let mut total = 0;
        let mut fp = 0;
        for (i, a) in names.iter().enumerate() {
            for b in &names[..i] {
                total += 1;
                fp += usize::from(similar(&normalized(a), &normalized(b)));
            }
        }
        assert_eq!((fp, total), (4, 780));
    }
    #[test]
    fn pictures() {
        assert_eq!(hash(9, 8, &[120; 216], 3), None);
        let data = (0..216)
            .map(|x| ((x / 3) * 73 % 251) as u8)
            .collect::<Vec<_>>();
        let a = hash(9, 8, &data, 3).unwrap();
        assert!(same_photo(Some(a), Some(a ^ 7)));
        assert!(!same_photo(Some(a), Some(!a)));
        assert!(!same_photo(None, None));
        let mut photos = Vec::new();
        let mut state = 7u32;
        for _ in 0..64 {
            let mut bytes = [0u8; 216];
            for b in &mut bytes {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                *b = (state >> 24) as u8;
            }
            let pic = hash(9, 8, &bytes, 3).unwrap();
            assert!(photos.iter().all(|&p| !same_photo(Some(pic), Some(p))));
            photos.push(pic);
        }
    }
}
