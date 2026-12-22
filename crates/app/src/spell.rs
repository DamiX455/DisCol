//! Corrector ortográfico del editor, con el de Windows (`ISpellChecker`):
//! los diccionarios son los idiomas instalados en el sistema, nada se
//! descarga y ningún texto sale del equipo.
//!
//! Memoria: el hilo «ortografia» y sus diccionarios existen desde la primera
//! palabra y se sueltan tras [`IDLE`] sin escribir. Apagado, nada.

use std::ops::Range;
use std::sync::Mutex;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::Duration;

const FILE: &str = "ortografia.ini";
/// Sin escribir durante este rato, los diccionarios se sueltan.
const IDLE: Duration = Duration::from_secs(60);
/// Sugerencias del menú.
pub const MAX_WORDS: usize = 5;
/// Palabras subrayadas a la vez y palabras ignoradas hasta cerrar la app.
const MAX_MARKS: usize = 64;
const MAX_IGNORED: usize = 256;
/// Idiomas que se ofrecen.
const LANGS: [&str; 3] = ["es", "en", "pt"];
/// [`Prefs::lang`] para dar por buena una palabra de cualquiera de ellos.
pub const ALL: &str = "todos";

/// Sugerencias sin red ni historial. Se completan palabras enteras al final
/// del borrador. Se omiten menciones, enlaces y fragmentos entre comillas invertidas.
pub fn completions(text: &str, lang: &str) -> Option<(usize, Vec<&'static str>)> {
    let word = text.split_whitespace().next_back()?;
    if !text.ends_with(word)
        || !(3..=24).contains(&word.len())
        || !word.chars().all(char::is_lowercase)
        || text.matches('`').count() % 2 == 1
    {
        return None;
    }
    let words = match lang.split('-').next()? {
        "en" => {
            "actually afternoon already amazing anyone anything available awesome beautiful because before birthday channel congratulations definitely different everyone everything exactly excellent favorite finally friends goodbye great hello important interesting invitation language later message minutes morning please probably question really remember server something sometimes sorry thanks together tomorrow tonight welcome yesterday"
        }
        "pt" => {
            "agora amanhã aniversário antes depois disponível então excelente obrigado obrigada mensagem minutos muito noite parabéns pessoal pergunta porque português preciso quando resposta servidor também trabalho verdade vocês"
        }
        _ => {
            "ahora alguien alguna algunos antes archivo archivos aunque buenas buenos canal canales claro compañero compañeros compartir completamente conexión conozco contraseña cuando cuenta cualquier después disponible disponibles discord dónde entonces entiendo español estamos estoy excelente favor feliz felicidades felicitaciones finalmente gracias grupo hasta hola horario importante información interesante invitación juego juegos jugar luego mañana muchas veces muchos mensaje mensajes mientras minutos momento necesito noche noches nosotros nunca parece perfecto permiso permisos podemos podría porque pregunta preguntas problema problemas próxima próximo puede puedes quiero realmente recuerdo respuesta reunión saludos siempre siguiente servidor servidores también tarde tardes tenemos tiempo todavía todos trabajo ustedes verdad viernes volver"
        }
    };
    let mut out = Vec::new();
    for candidate in words.split_ascii_whitespace() {
        if candidate != word && candidate.starts_with(word) && !out.contains(&candidate) {
            out.push(candidate);
            if out.len() == 3 {
                break;
            }
        }
    }
    (!out.is_empty()).then_some((text.len() - word.len(), out))
}

#[cfg(test)]
#[test]
fn local_completions() {
    assert_eq!(completions("¡Sí! mañ", "es-CO"), Some((7, vec!["mañana"])));
    assert_eq!(completions("tom", "en-US").unwrap().1, ["tomorrow"]);
    assert_eq!(
        completions("obr", "pt-BR").unwrap().1,
        ["obrigado", "obrigada"]
    );
    for text in ["ma", "mañana", "@mañ", "https://mañ", "`mañ", "mañ "] {
        assert!(completions(text, "es").is_none());
    }
}

// ------------------------------------------------------------------ ajustes

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Prefs {
    pub on: bool,
    /// "" el de Windows, [`ALL`] o un idioma («es-ES»).
    pub lang: String,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            on: true,
            lang: String::new(),
        }
    }
}

impl Prefs {
    pub fn parse(s: &str) -> Prefs {
        let mut p = Prefs::default();
        for line in s.lines() {
            match line.split_once('=').map(|(k, v)| (k.trim(), v.trim())) {
                Some(("activo", "0")) => p.on = false,
                Some(("activo", "1")) => p.on = true,
                Some(("idioma", v)) if v == ALL || v.is_empty() || offered(v) => {
                    p.lang = v.to_owned();
                }
                _ => {}
            }
        }
        p
    }

    pub fn to_text(&self) -> String {
        format!("activo={}\nidioma={}\n", u8::from(self.on), self.lang)
    }
}

static PREFS: Mutex<Option<Prefs>> = Mutex::new(None);

pub fn get() -> Prefs {
    let mut g = PREFS.lock().unwrap_or_else(|e| e.into_inner());
    g.get_or_insert_with(|| {
        crate::prefs::read(FILE).map_or_else(Prefs::default, |s| Prefs::parse(&s))
    })
    .clone()
}

/// Guarda y suelta lo cargado: el siguiente texto usa lo nuevo.
pub fn set(p: Prefs) {
    let text = p.to_text();
    *PREFS.lock().unwrap_or_else(|e| e.into_inner()) = Some(p);
    crate::prefs::save(FILE, &text);
    release();
}

// ------------------------------------------------------------- lógica pura

/// «es-MX» es de los que se ofrecen; «ca-ES», no.
fn offered(tag: &str) -> bool {
    tag.len() <= 16
        && tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        && LANGS.contains(&primary(tag).as_str())
}

fn primary(tag: &str) -> String {
    tag.split('-').next().unwrap_or("").to_ascii_lowercase()
}

/// Los idiomas con los que se comprueba, de los instalados.
fn choose(pref: &str, system: &str, installed: &[String]) -> Vec<String> {
    let has = |tag: &str| {
        let same = installed.iter().find(|t| t.eq_ignore_ascii_case(tag));
        // El mismo idioma de otra región.
        same.or_else(|| installed.iter().find(|t| primary(t) == primary(tag)))
            .cloned()
    };
    if pref == ALL {
        // Uno por idioma: con los de todas las regiones no se gana nada.
        return LANGS
            .iter()
            .filter_map(|l| {
                if primary(system) == *l {
                    has(system)
                } else {
                    has(l)
                }
            })
            .collect();
    }
    let one = (!pref.is_empty())
        .then(|| has(pref))
        .flatten()
        .or_else(|| has(system))
        .or_else(|| installed.first().cloned());
    one.into_iter().collect()
}

/// `text` con lo que no es prosa en blanco, unidad UTF-16 por unidad:
/// código, enlaces, menciones, canales, emojis, órdenes y palabras con
/// cifras. `forms`: menciones elegidas, que pueden llevar espacios.
pub fn mask(text: &str, forms: &[String]) -> String {
    let mut hide: Vec<Range<usize>> = Vec::new();
    code(text, &mut hide);
    for f in forms.iter().filter(|f| !f.is_empty()) {
        hide.extend(text.match_indices(f.as_str()).map(|(i, m)| i..i + m.len()));
    }
    // `<@1>`, `<:gato:2>`, `<t:3>`, `<https://…>`.
    let mut at = 0;
    while let Some(open) = text[at..].find('<').map(|i| at + i) {
        let end = text[open..]
            .find(|c: char| c == '>' || c.is_whitespace())
            .map(|i| open + i);
        match end.filter(|&e| text.as_bytes()[e] == b'>') {
            Some(e) => {
                hide.push(open..e + 1);
                at = e + 1;
            }
            None => at = open + 1,
        }
    }
    let mut start = None;
    for (i, c) in text.char_indices().chain([(text.len(), ' ')]) {
        if !c.is_whitespace() {
            start.get_or_insert(i);
        } else if let Some(s) = start.take()
            && !prose(&text[s..i], s == 0)
        {
            hide.push(s..i);
        }
    }
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        if hide.iter().any(|r| r.contains(&i)) || symbol(c) {
            out.extend(std::iter::repeat_n(' ', c.len_utf16()));
        } else {
            out.push(c);
        }
    }
    out
}

/// Bloques ``` y trozos `así`; uno sin cerrar llega hasta el final.
fn code(text: &str, hide: &mut Vec<Range<usize>>) {
    let mut at = 0;
    while let Some(open) = text[at..].find('`').map(|i| at + i) {
        let ticks = if text[open..].starts_with("```") {
            "```"
        } else {
            "`"
        };
        let body = open + ticks.len();
        let end = text[body..]
            .find(ticks)
            .map_or(text.len(), |i| body + i + ticks.len());
        hide.push(open..end);
        at = end;
    }
}

/// ¿Es texto normal este trozo sin espacios?
fn prose(token: &str, first: bool) -> bool {
    let t = token.trim_start_matches(['(', '«', '"', '*', '_', '~', '|', '¿', '¡']);
    if t.starts_with(['@', '#', '<']) || (first && t.starts_with('/')) {
        return false;
    }
    // `:emoji:` en cualquier parte del trozo.
    if t.matches(':').count() >= 2 || t.contains("://") || t.starts_with("www.") {
        return false;
    }
    if t.contains(['@', '\\', '_', '=']) || t.chars().any(|c| c.is_ascii_digit()) {
        return false;
    }
    // «pagina.com», «archivo.txt»: un punto entre letras.
    let mut last = ' ';
    let mut inside = false;
    for c in t.chars() {
        if last.is_alphabetic() && c == '.' {
            inside = true;
        } else if inside && c.is_alphabetic() && last == '.' {
            return false;
        } else {
            inside = false;
        }
        last = c;
    }
    true
}

/// Emojis y sus modificadores.
fn symbol(c: char) -> bool {
    matches!(c as u32, 0x200D | 0x20E3 | 0x2190..=0x2BFF | 0x3030..=0x303D | 0xFE00..=0xFE0F | 0x1F000..)
}

/// De unidades UTF-16 de Windows a bytes del texto. Las posiciones fuera
/// del texto o dentro de un carácter se descartan.
fn to_bytes(text: &str, spans: &[(u32, u32)]) -> Vec<Range<usize>> {
    let find = |unit: u32| {
        let mut at = 0u32;
        for (i, c) in text.char_indices() {
            if at == unit {
                return Some(i);
            }
            at += c.len_utf16() as u32;
        }
        (at == unit).then_some(text.len())
    };
    spans
        .iter()
        .filter_map(|&(start, len)| Some(find(start)?..find(start.checked_add(len)?)?))
        .filter(|r| !r.is_empty())
        .collect()
}

/// Mal en todos los idiomas: los errores del primero que repiten los demás.
fn in_all(lists: Vec<Vec<(u32, u32)>>) -> Vec<(u32, u32)> {
    let mut lists = lists.into_iter();
    let mut out = lists.next().unwrap_or_default();
    for other in lists {
        out.retain(|a| other.iter().any(|b| a.0 < b.0 + b.1 && b.0 < a.0 + a.1));
    }
    out.truncate(MAX_MARKS);
    out
}

// --------------------------------------------------------------------- hilo

type Marks = Box<dyn FnOnce(Vec<Range<usize>>) + Send>;
type Words = Box<dyn FnOnce(Vec<String>) + Send>;

enum Job {
    Check(String, Vec<String>, Marks),
    Suggest(String, Words),
    Add(String),
    Languages(Words),
}

/// Quien tenga el candado decide: el hilo no se va con un encargo en la
/// cola, ni se le manda uno a un hilo que ya se fue.
static WORKER: Mutex<Option<Sender<Job>>> = Mutex::new(None);
static IGNORED: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn send(job: Job) {
    let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
    let job = match slot.as_ref() {
        Some(tx) => match tx.send(job) {
            Ok(()) => return,
            Err(e) => e.0,
        },
        None => job,
    };
    let (tx, rx) = channel();
    let _ = tx.send(job);
    let spawned = std::thread::Builder::new()
        .name("ortografia".into())
        .spawn(move || run(&rx));
    *slot = spawned.is_ok().then_some(tx);
}

/// Suelta los diccionarios ya.
pub fn release() {
    WORKER.lock().unwrap_or_else(|e| e.into_inner()).take();
}

fn run(rx: &Receiver<Job>) {
    let engine = engine::Engine::new();
    loop {
        let job = match rx.recv_timeout(IDLE) {
            Ok(job) => job,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                let mut slot = WORKER.lock().unwrap_or_else(|e| e.into_inner());
                match rx.try_recv() {
                    Ok(job) => job,
                    Err(_) => {
                        slot.take();
                        break;
                    }
                }
            }
        };
        match job {
            Job::Check(text, forms, done) => {
                let spans = engine.check(&mask(&text, &forms));
                let mut marks = to_bytes(&text, &spans);
                let ignored = IGNORED.lock().unwrap_or_else(|e| e.into_inner());
                marks.retain(|r| !ignored.iter().any(|w| *w == text[r.clone()]));
                drop(ignored);
                done(marks);
            }
            Job::Suggest(word, done) => done(engine.suggest(&word)),
            Job::Add(word) => engine.add(&word),
            Job::Languages(done) => done(engine.installed().to_vec()),
        }
    }
    drop(engine);
    // Los diccionarios ya no están: esos megas vuelven a Windows.
    crate::system::trim_working_set();
}

/// Busca las palabras mal escritas; `done` corre en el hilo del corrector.
pub fn check(
    text: String,
    forms: Vec<String>,
    done: impl FnOnce(Vec<Range<usize>>) + Send + 'static,
) {
    send(Job::Check(text, forms, Box::new(done)));
}

pub fn suggest(word: String, done: impl FnOnce(Vec<String>) + Send + 'static) {
    send(Job::Suggest(word, Box::new(done)));
}

/// «Añadir al diccionario»: el del usuario de Windows, que comparten las
/// demás aplicaciones.
pub fn add(word: String) {
    ignore(&word);
    // Las pruebas y la app falsa no tocan el diccionario de nadie.
    if !crate::prefs::is_volatile() {
        send(Job::Add(word));
    }
}

/// Hasta cerrar DisCol.
pub fn ignore(word: &str) {
    let mut list = IGNORED.lock().unwrap_or_else(|e| e.into_inner());
    if list.len() < MAX_IGNORED && !list.iter().any(|w| w == word) {
        list.push(word.to_owned());
    }
}

/// Los idiomas instalados que se ofrecen.
pub fn languages(done: impl FnOnce(Vec<String>) + Send + 'static) {
    send(Job::Languages(Box::new(done)));
}

#[cfg(windows)]
mod engine {
    use windows::Win32::Globalization::{
        CORRECTIVE_ACTION_GET_SUGGESTIONS, CORRECTIVE_ACTION_REPLACE, GetUserDefaultLocaleName,
        ISpellChecker, ISpellCheckerFactory, SpellCheckerFactory,
    };
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
        CoTaskMemFree, CoUninitialize, IEnumString,
    };
    use windows::core::{HSTRING, PWSTR};

    pub struct Engine {
        checkers: Vec<ISpellChecker>,
        installed: Vec<String>,
        /// Se suelta el último: los anteriores son de este apartamento.
        _com: Com,
    }

    struct Com(bool);

    impl Drop for Com {
        fn drop(&mut self) {
            if self.0 {
                // SAFETY: empareja el CoInitializeEx de este mismo hilo, ya
                // sin objetos vivos.
                unsafe { CoUninitialize() }
            }
        }
    }

    /// Copia y libera las cadenas del enumerador, `max` como mucho.
    fn strings(list: &IEnumString, max: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < max {
            let mut one = [PWSTR::null()];
            // SAFETY: hueco para una cadena; la que llega es nuestra y se
            // libera con CoTaskMemFree.
            unsafe {
                let _ = list.Next(&mut one, None);
                if one[0].is_null() {
                    break;
                }
                let s = one[0].to_string();
                CoTaskMemFree(Some(one[0].as_ptr().cast()));
                out.extend(s.ok());
            }
        }
        out
    }

    fn system_locale() -> String {
        let mut buf = [0u16; 85];
        // SAFETY: un búfer del tamaño máximo de un nombre de idioma.
        let n = unsafe { GetUserDefaultLocaleName(&mut buf) };
        let n = usize::try_from(n).unwrap_or(0).saturating_sub(1);
        String::from_utf16_lossy(&buf[..n.min(buf.len())])
    }

    impl Engine {
        pub fn new() -> Engine {
            // SAFETY: COM en este hilo, que es solo del corrector; los
            // objetos no salen de él y mueren antes que `_com`.
            unsafe {
                let com = Com(CoInitializeEx(None, COINIT_MULTITHREADED).is_ok());
                let mut e = Engine {
                    checkers: Vec::new(),
                    installed: Vec::new(),
                    _com: com,
                };
                let factory: windows::core::Result<ISpellCheckerFactory> =
                    CoCreateInstance(&SpellCheckerFactory, None, CLSCTX_INPROC_SERVER);
                let Ok(factory) = factory else {
                    eprintln!("ortografía: Windows no tiene corrector");
                    return e;
                };
                if let Ok(list) = factory.SupportedLanguages() {
                    e.installed = strings(&list, 512);
                    e.installed.retain(|t| super::offered(t));
                }
                for tag in super::choose(&super::get().lang, &system_locale(), &e.installed) {
                    e.checkers
                        .extend(factory.CreateSpellChecker(&HSTRING::from(tag)).ok());
                }
                e
            }
        }

        pub fn installed(&self) -> &[String] {
            &self.installed
        }

        /// (inicio, longitud) en unidades UTF-16.
        pub fn check(&self, text: &str) -> Vec<(u32, u32)> {
            let text = HSTRING::from(text);
            let lists = self.checkers.iter().map(|c| {
                let mut out = Vec::new();
                // SAFETY: llamadas COM normales en el hilo del corrector.
                unsafe {
                    let Ok(errors) = c.Check(&text) else {
                        return out;
                    };
                    // Tope por si un corrector ajeno no acabara nunca.
                    for _ in 0..1024 {
                        let mut one = None;
                        let _ = errors.Next(&mut one);
                        let Some(error) = one else { break };
                        // Las palabras repetidas (borrar) no se marcan.
                        let wrong = error.CorrectiveAction().is_ok_and(|a| {
                            a == CORRECTIVE_ACTION_GET_SUGGESTIONS || a == CORRECTIVE_ACTION_REPLACE
                        });
                        if let (true, Ok(start), Ok(len)) =
                            (wrong, error.StartIndex(), error.Length())
                        {
                            out.push((start, len));
                        }
                    }
                }
                out
            });
            super::in_all(lists.collect())
        }

        pub fn suggest(&self, word: &str) -> Vec<String> {
            let word = HSTRING::from(word);
            let mut out: Vec<String> = Vec::new();
            for c in &self.checkers {
                // SAFETY: como en `check`.
                let Ok(list) = (unsafe { c.Suggest(&word) }) else {
                    continue;
                };
                for s in strings(&list, super::MAX_WORDS) {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
            out.truncate(super::MAX_WORDS);
            out
        }

        pub fn add(&self, word: &str) {
            if let Some(c) = self.checkers.first() {
                // SAFETY: como en `check`.
                if let Err(e) = unsafe { c.Add(&HSTRING::from(word)) } {
                    eprintln!("ortografía: no se pudo añadir: {e}");
                }
            }
        }
    }
}

#[cfg(not(windows))]
mod engine {
    pub struct Engine;
    impl Engine {
        pub fn new() -> Engine {
            Engine
        }
        pub fn installed(&self) -> &[String] {
            &[]
        }
        pub fn check(&self, _text: &str) -> Vec<(u32, u32)> {
            Vec::new()
        }
        pub fn suggest(&self, _word: &str) -> Vec<String> {
            Vec::new()
        }
        pub fn add(&self, _word: &str) {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn left(text: &str) -> String {
        let out = mask(text, &["@Ana María".into()]);
        assert_eq!(out.encode_utf16().count(), text.encode_utf16().count());
        out.split_whitespace().collect::<Vec<_>>().join(" ")
    }

    #[test]
    fn only_prose_is_checked() {
        for (text, want) in [
            ("hola `cod mal` adios", "hola adios"),
            ("a ```let x\nfoo``` b `sin cerrar", "a b"),
            ("mira https://exmple.com/abc ya", "mira ya"),
            ("www.algo.es y pagina.com fin.", "y fin."),
            ("@Ana María dice ola", "dice ola"),
            ("@pepe en #genral (@otro)", "en"),
            ("<@123> <:gatto:9> <t:1:R> 3<4", ""),
            ("qe :gatto: 😀 tal❤️ bien", "qe tal bien"),
            ("/giphy ola", "ola"),
            ("ya/no 10kg v2 user_name a@b.c", "ya/no"),
            ("fin.Otra", ""),
            ("puntos... seguidos", "puntos... seguidos"),
        ] {
            assert_eq!(left(text), want, "{text}");
        }
    }

    #[test]
    fn windows_units_become_bytes() {
        let text = "😀 añño fin";
        // El emoji ocupa dos unidades y cuatro bytes; la ñ, una y dos.
        let r = to_bytes(text, &[(3, 4), (8, 3), (1, 2), (90, 1), (3, 0)]);
        let words: Vec<&str> = r.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(words, ["añño", "fin"]);
    }

    #[test]
    fn a_word_is_wrong_only_in_every_language() {
        let es = vec![(0, 4), (10, 3)];
        let en = vec![(0, 4), (5, 4)];
        assert_eq!(in_all(vec![es.clone(), en]), [(0, 4)]);
        assert_eq!(in_all(vec![es.clone()]), es);
        assert!(in_all(vec![es, vec![]]).is_empty());
        assert!(in_all(vec![]).is_empty());
    }

    #[test]
    fn language_follows_the_choice_then_windows() {
        let all: Vec<String> = ["en-GB", "en-US", "es-ES", "es-MX", "pt-BR"]
            .map(String::from)
            .to_vec();
        assert_eq!(choose("", "es-MX", &all), ["es-MX"]);
        // Windows en una región sin diccionario propio.
        assert_eq!(choose("", "es-CO", &all), ["es-ES"]);
        assert_eq!(choose("pt-BR", "es-ES", &all), ["pt-BR"]);
        // El elegido ya no está instalado.
        assert_eq!(choose("pt-BR", "es-ES", &all[..4]), ["es-ES"]);
        assert_eq!(choose("", "fr-FR", &all), ["en-GB"]);
        assert_eq!(choose(ALL, "es-MX", &all), ["es-MX", "en-GB", "pt-BR"]);
        assert!(choose("", "es-ES", &[]).is_empty());
    }

    #[test]
    fn prefs_round_trip() {
        let p = Prefs {
            on: false,
            lang: "es-MX".into(),
        };
        assert_eq!(Prefs::parse(&p.to_text()), p);
        assert_eq!(Prefs::parse("activo=x\nidioma=../x"), Prefs::default());
    }

    /// Con el corrector de verdad de este Windows; no escribe en ningún
    /// diccionario.
    #[cfg(windows)]
    #[test]
    fn windows_finds_a_misspelled_word() {
        let (tx, rx) = channel();
        let langs = tx.clone();
        languages(move |l| drop(langs.send(l)));
        let installed = rx.recv_timeout(Duration::from_secs(20)).unwrap();
        if installed.is_empty() {
            eprintln!("sin diccionarios es/en/pt: no se comprueba");
            return;
        }
        let (mtx, mrx) = channel();
        let text = "xqzvhola 😀 xqzvbien @xqzvno";
        check(text.into(), vec![], move |m| drop(mtx.send(m)));
        let marks = mrx.recv_timeout(Duration::from_secs(20)).unwrap();
        let words: Vec<&str> = marks.iter().map(|r| &text[r.clone()]).collect();
        assert_eq!(words, ["xqzvhola", "xqzvbien"]);
        suggest("xqzvhola".into(), move |s| drop(tx.send(s)));
        assert!(rx.recv_timeout(Duration::from_secs(20)).unwrap().len() <= MAX_WORDS);
        // Soltar y volver a usar.
        release();
        ignore("xqzvbien");
        let (mtx, mrx) = channel();
        check(text.into(), vec![], move |m| drop(mtx.send(m)));
        assert_eq!(mrx.recv_timeout(Duration::from_secs(20)).unwrap().len(), 1);
    }
}
