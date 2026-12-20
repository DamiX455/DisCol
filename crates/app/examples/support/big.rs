//! `DL_MOCK_GRANDE=N`: una cuenta con N servidores grandes de más en el
//! READY, con el volumen de una cuenta real (miles de canales, roles con
//! reglas por categoría, emojis, hilos, lecturas y MD). Se escribe y se
//! comprime servidor a servidor: el mock no guarda el JSON, y la memoria
//! medida es la de la app.

use std::fmt::Write;

use flate2::{Compress, FlushCompress};

/// Cuántos servidores se piden (0 sin la variable).
pub fn guilds() -> u64 {
    std::env::var("DL_MOCK_GRANDE")
        .ok()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

const WORDS: [&str; 16] = [
    "general",
    "anuncios",
    "clips-y-capturas",
    "soporte",
    "memes",
    "música",
    "off-topic",
    "sugerencias",
    "buscar-equipo",
    "noticias",
    "presentaciones",
    "bots",
    "torneos",
    "arte",
    "programación",
    "ayuda-técnica",
];
const MARKS: [&str; 4] = ["", "💬┃", "🎮・", ""];
const TIME: u64 = 1_200_000_000_000_000_000;

/// Generador fijo: cada medida usa la misma cuenta.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % n
    }
}

fn base(g: u64) -> u64 {
    500_000_000_000_000_000 + g * 1_000_000_000_000
}

/// El canal número `i` de un paseo largo: cada uno en otro servidor y nunca
/// el mismo dos veces seguidas. Algunos son de voz o categorías: abrirlos
/// solo enseña la ventana.
pub fn channel(i: u64) -> u64 {
    let g = i % guilds().max(1);
    base(g) + 2 + (i * 7) % (channels(g) - 2)
}

/// Canales de texto o voz del servidor `g`: de 90 a 440.
fn channels(g: u64) -> u64 {
    90 + (g * 137) % 350
}

fn rules(rng: &mut Rng, b: u64, out: &mut String) {
    out.push('[');
    let n = 2 + rng.below(6);
    for i in 0..n {
        let id = if i == 0 {
            b
        } else {
            b + 100_000 + rng.below(80)
        };
        let _ = write!(
            out,
            "{}{{\"id\":\"{id}\",\"type\":0,\"allow\":\"{}\",\"deny\":\"{}\"}}",
            if i == 0 { "" } else { "," },
            [0u64, 1024, 3072, 1_049_600, 380_104_723_520][rng.below(5) as usize],
            if i == 0 {
                [0, 1024, 2048][rng.below(3) as usize]
            } else {
                0
            },
        );
    }
    out.push(']');
}

fn guild(g: u64, me: u64) -> String {
    let b = base(g);
    let rng = &mut Rng(0x9E37_79B9_7F4A_7C15 ^ (g + 1));
    let mut o = String::with_capacity(256 << 10);
    let _ = write!(
        o,
        "{{\"id\":\"{b}\",\"properties\":{{\"id\":\"{b}\",\"name\":\"Servidor grande {g}\",\"icon\":\"a_{:032x}\",\"owner_id\":\"42\",\"features\":[\"COMMUNITY\",\"NEWS\",\"ANIMATED_ICON\"],\"default_message_notifications\":1,\"description\":\"Comunidad de prueba\",\"premium_tier\":3}},\"member_count\":52341,\"large\":true,\"joined_at\":\"2023-04-01T10:00:00.000000+00:00\",\"members\":[{{\"user_id\":\"{me}\",\"roles\":[\"{}\",\"{}\"]}}],\"roles\":[",
        u128::from(rng.0) * 7,
        b + 100_003,
        b + 100_017
    );
    let roles = 60 + (g * 53) % 180;
    for r in 0..roles {
        let id = if r == 0 { b } else { b + 100_000 + r };
        let _ = write!(
            o,
            "{}{{\"id\":\"{id}\",\"name\":\"{} {r}\",\"permissions\":\"{}\",\"position\":{r},\"color\":{},\"colors\":{{\"primary_color\":0,\"secondary_color\":null,\"tertiary_color\":null}},\"hoist\":{},\"managed\":false,\"mentionable\":false,\"icon\":null,\"unicode_emoji\":null,\"flags\":0}}",
            if r == 0 { "" } else { "," },
            if r == 0 {
                "@everyone"
            } else {
                ["Nivel", "Equipo de moderación", "★ Colaborador ★"][(r % 3) as usize]
            },
            1_071_698_660_929u64 ^ (rng.below(8) << 20),
            rng.below(0xFF_FFFF),
            r % 9 == 1,
        );
    }
    o.push_str("],\"emojis\":[");
    for e in 0..(50 + (g * 71) % 230) {
        let _ = write!(
            o,
            "{}{{\"id\":\"{}\",\"name\":\"{}{e}\",\"roles\":[],\"require_colons\":true,\"managed\":false,\"animated\":{},\"available\":true}}",
            if e == 0 { "" } else { "," },
            b + 200_000 + e,
            ["pepe", "kekw_", "blobcat_dance_", "discol_muy_contento_"][(e % 4) as usize],
            e % 3 == 0
        );
    }
    o.push_str("],\"stickers\":[],\"channels\":[");
    let mut shared = String::new();
    let mut parent = 0;
    for c in 0..channels(g) {
        let id = b + 1 + c;
        let category = c % 12 == 0;
        if category {
            shared.clear();
            rules(rng, b, &mut shared);
            parent = id;
        }
        // La mayoría de los canales están sincronizados con su categoría.
        let own = if !category && rng.below(5) == 0 {
            let mut s = String::new();
            rules(rng, b, &mut s);
            Some(s)
        } else {
            None
        };
        let word = WORDS[rng.below(16) as usize];
        let mark = MARKS[rng.below(4) as usize];
        let kind = if category {
            4
        } else {
            [0, 0, 0, 0, 2, 5, 15][rng.below(7) as usize]
        };
        let _ = write!(
            o,
            "{}{{\"id\":\"{id}\",\"type\":{kind},\"name\":\"{mark}{word}-{c}\",\"position\":{c},\"flags\":0,\"parent_id\":{},\"permission_overwrites\":{}",
            if c == 0 { "" } else { "," },
            if category {
                "null".into()
            } else {
                format!("\"{parent}\"")
            },
            own.as_deref().unwrap_or(&shared),
        );
        if !category {
            let _ = write!(
                o,
                ",\"topic\":\"Normas en el canal de reglas. Tema número {c} del servidor {g}.\",\"rate_limit_per_user\":5,\"nsfw\":false,\"last_message_id\":\"{}\"",
                TIME + rng.below(1 << 50)
            );
        }
        o.push('}');
    }
    o.push_str("],\"threads\":[");
    for t in 0..15 {
        let _ = write!(
            o,
            "{}{{\"id\":\"{}\",\"type\":11,\"name\":\"Hilo con un título largo {t}\",\"parent_id\":\"{}\",\"last_message_id\":\"{}\",\"member_count\":20,\"message_count\":300,\"thread_metadata\":{{\"archived\":false,\"locked\":false,\"auto_archive_duration\":4320}}}}",
            if t == 0 { "" } else { "," },
            b + 300_000 + t,
            b + 2 + t * 3,
            TIME + rng.below(1 << 50)
        );
    }
    o.push_str("]}");
    o
}

/// Mete los servidores, lecturas, MD y personas de más en el READY `small`
/// (la trama entera) y la devuelve ya comprimida, con `t` por delante
/// como la envía Discord.
pub fn deflate_ready(c: &mut Compress, small: &str, me: u64) -> Vec<u8> {
    let n = guilds();
    let mut out = Vec::with_capacity(1 << 20);
    let mut put = |s: &str, flush: FlushCompress| {
        let mut rest = s.as_bytes();
        loop {
            out.reserve(64 << 10);
            let before = c.total_in();
            c.compress_vec(rest, &mut out, flush).unwrap();
            rest = &rest[(c.total_in() - before) as usize..];
            if rest.is_empty() && out.len() < out.capacity() {
                break;
            }
        }
    };
    let small = format!(
        "{{\"t\":\"READY\",{}",
        small
            .strip_prefix('{')
            .expect("una trama")
            .replace(",\"t\":\"READY\"", "")
    );
    let small = small.as_str();
    // Los puntos de inserción, en el orden en que salen en la trama.
    let mut cuts: Vec<(usize, u8)> = [
        ("\"guilds\":[", 0u8),
        ("\"private_channels\":[", 1),
        ("\"read_state\":{\"entries\":[", 2),
        ("\"users\":[", 3),
        ("\"user_guild_settings\":{\"entries\":[", 4),
    ]
    .iter()
    .map(|(key, what)| (small.find(key).expect("READY del mock") + key.len(), *what))
    .collect();
    cuts.sort_unstable();
    let mut from = 0;
    for (at, what) in cuts {
        put(&small[from..at], FlushCompress::None);
        from = at;
        let rng = &mut Rng(77);
        match what {
            0 => {
                for g in 0..n {
                    put(&guild(g, me), FlushCompress::None);
                    put(",", FlushCompress::None);
                }
            }
            1 => {
                for d in 0..n * 8 {
                    put(
                        &format!(
                            "{{\"id\":\"{}\",\"type\":1,\"flags\":0,\"recipient_ids\":[\"{}\"],\"last_message_id\":\"{}\"}},",
                            600_000_000_000_000_000 + d,
                            610_000_000_000_000_000 + d,
                            TIME - 1 - rng.below(1 << 50)
                        ),
                        FlushCompress::None,
                    );
                }
            }
            2 => {
                for g in 0..n {
                    for ch in (1..channels(g)).filter(|c| c % 12 != 0 && c % 2 == 0) {
                        put(
                            &format!(
                                "{{\"id\":\"{}\",\"last_message_id\":\"{}\",\"mention_count\":0,\"last_pin_timestamp\":\"2025-01-01T00:00:00+00:00\",\"flags\":1,\"last_viewed\":3712}},",
                                base(g) + 1 + ch,
                                TIME + rng.below(1 << 50)
                            ),
                            FlushCompress::None,
                        );
                    }
                }
            }
            3 => {
                for u in 0..n * 25 {
                    put(
                        &format!(
                            "{{\"id\":\"{}\",\"username\":\"persona_numero_{u}\",\"global_name\":\"Persona {u}\",\"avatar\":null,\"discriminator\":\"0\",\"public_flags\":0,\"avatar_decoration_data\":null,\"clan\":null}},",
                            610_000_000_000_000_000 + u
                        ),
                        FlushCompress::None,
                    );
                }
            }
            _ => {
                for g in 0..n {
                    let overrides: Vec<String> = (1..12)
                        .map(|c| format!("{{\"channel_id\":\"{}\",\"message_notifications\":3,\"muted\":true,\"mute_config\":null,\"collapsed\":false,\"flags\":0}}", base(g) + 1 + c * 5))
                        .collect();
                    put(
                        &format!(
                            "{{\"guild_id\":\"{}\",\"message_notifications\":1,\"muted\":false,\"suppress_everyone\":true,\"suppress_roles\":false,\"mobile_push\":true,\"flags\":0,\"version\":12,\"channel_overrides\":[{}]}},",
                            base(g),
                            overrides.join(",")
                        ),
                        FlushCompress::None,
                    );
                }
            }
        }
    }
    put(&small[from..], FlushCompress::Sync);
    eprintln!("mock: READY grande, {} KB comprimidos", out.len() >> 10);
    out
}

/// Una conversación de servidor grande: 40 personas con avatar y textos en
/// varias escrituras (cada una carga su fuente), no tres personas fijas.
pub fn crowd(messages: &mut [serde_json::Value], keep: u64) {
    if guilds() == 0 {
        return;
    }
    const TEXTS: [&str; 8] = [
        "¿Alguien para una partida esta noche? Somos tres 🎮🔥",
        "Привет всем! Кто сегодня играет?",
        "こんにちは、新しいイベントはいつ始まりますか？",
        "مرحبا، هل يوجد أحد هنا؟",
        "lol 😂😂 eso fue *increíble*, pásame el clip",
        "안녕하세요 여러분, 반갑습니다",
        "Nuevo parche: **más rápido**, menos memoria y ~~errores~~ 🐛 <:pepe:500000000000200001>",
        "大家好，请看公告频道",
    ];
    let keep = keep.to_string();
    for (i, m) in messages.iter_mut().enumerate() {
        if m["author"]["id"].as_str() != Some(&keep) {
            continue;
        }
        let n = (i as u64 * 7) % 40;
        m["author"] = serde_json::json!({
            "id": (610_000_000_000_000_000 + n).to_string(),
            "username": format!("persona_numero_{n}"),
            "global_name": format!("Persona {n}"),
            "avatar": format!("{:032x}", n + 1),
        });
        m["content"] = format!("{} ({i})", TEXTS[i % TEXTS.len()]).into();
    }
}
