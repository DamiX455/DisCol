//! The editor's autocompletion (`@usuario`, `#canal`, `:emoji`). The lists
//! are built here from the Store; Slint only shows them and reports picks by
//! index. The picker itself is `ui/selector.rs`.

use super::*;
use crate::SuggestItem;
use crate::compose::{self, Trigger};
use dl_core::permissions::has_channel;

/// Suggestions shown at most under the editor.
pub const MAX_SUGGESTIONS: usize = 8;
/// Side of an emoji cell picture in the picker and the suggestions.
const PICKER_EMOJI_SIDE: u32 = 28;

const SUGGEST_AVATAR_SIDE: u32 = 24;

/// One entry of the suggestions or the picker.
#[derive(Debug, Clone, PartialEq)]
pub enum Pick {
    User {
        id: u64,
        name: String,
        /// Nombre de usuario, por el que también se busca.
        username: String,
        avatar: Option<CompactString>,
    },
    Role {
        id: u64,
        name: String,
    },
    /// `everyone` o `here`.
    Everyone(&'static str),
    Channel {
        id: u64,
        name: String,
    },
    Text(&'static str),
    Unicode(&'static str),
    /// Custom emoji of the open guild.
    Custom {
        id: u64,
        name: String,
        animated: bool,
    },
}

impl Pick {
    /// Discord's reaction key.
    pub(super) fn reaction_key(&self) -> Option<String> {
        match self {
            Pick::Unicode(e) => Some((*e).to_owned()),
            Pick::Custom { id, name, .. } => Some(format!("{name}:{id}")),
            _ => None,
        }
    }

    /// What goes into the editor, and the syntax it stands for.
    pub(super) fn editor_text(&self) -> (String, Option<String>) {
        match self {
            Pick::User { id, name, .. } => (format!("@{name}"), Some(format!("<@{id}>"))),
            Pick::Role { id, name } => (format!("@{name}"), Some(format!("<@&{id}>"))),
            Pick::Everyone(what) => (format!("@{what}"), None),
            Pick::Channel { id, name } => (format!("#{name}"), Some(format!("<#{id}>"))),
            Pick::Text(e) | Pick::Unicode(e) => ((*e).to_owned(), None),
            Pick::Custom { id, name, animated } => (
                format!(":{name}:"),
                Some(format!(
                    "<{}:{name}:{id}>",
                    if *animated { "a" } else { "" }
                )),
            ),
        }
    }
}

/// Custom emoji of `guild` the picker offers: (id, name, animated).
pub fn guild_emojis(store: &Store, guild: u64) -> Vec<(u64, String, bool)> {
    store
        .guild_emojis(guild)
        .iter()
        .map(|e| (e.id, display_line(&e.name), e.animated))
        .collect()
}

/// Ping a todos, a los conectados y a roles no mencionables.
const MENTION_EVERYONE: u64 = 1 << 17;

/// Who `@query` can name from channel `open`: the people of the DM or
/// group, the authors of its cached messages (newest first) and the open
/// member list, found by shown name or username; then roles, @everyone and
/// @here where the server lets us. Ranked.
pub fn user_suggestions(store: &Store, open: u64, query: &str, max: usize) -> Vec<Pick> {
    let me = store.me().id;
    let mut seen: Vec<u64> = Vec::new();
    let mut hits: Vec<(u8, usize, Pick)> = Vec::new();
    let mut order = 0;
    let mut consider = |id: u64, name: &str, username: &str, avatar: Option<CompactString>| {
        if id == me || seen.contains(&id) {
            return;
        }
        seen.push(id);
        order += 1;
        let (name, username) = (display_line(name), display_line(username));
        let by_name = compose::rank(query, &name);
        if let Some(r) = by_name
            .into_iter()
            .chain(compose::rank(query, &username))
            .min()
        {
            let pick = Pick::User {
                id,
                name,
                username,
                avatar,
            };
            hits.push((r, order, pick));
        }
    };
    for u in store.dm(open).iter().flat_map(|dm| dm.recipients()) {
        consider(u.id, u.display_name(), &u.username, u.avatar.clone());
    }
    let guild = store.channel_ref(open).and_then(|c| c.guild);
    for m in store.messages(open).iter().rev() {
        let (name, avatar) = store.user_look(guild, &m.author);
        consider(m.author.id, &name, &m.author.username, avatar);
    }
    let listed = store.member_list().filter(|l| Some(l.guild) == guild);
    for row in listed.iter().flat_map(|l| &l.rows) {
        if let dl_core::member_list::Row::Member(m) = row {
            consider(m.id, &m.name, &m.username, m.avatar.clone());
        }
    }
    if let Some(g) = guild.and_then(|g| store.guilds().iter().find(|x| x.id == g)) {
        let all = has_channel(g, open, me, MENTION_EVERYONE);
        let mut add = |name: &str, pick: Pick| {
            if let Some(r) = compose::rank(query, name) {
                hits.push((r, usize::MAX, pick));
            }
        };
        for (id, name) in store.mentionable_roles(g.id, all) {
            let name = display_line(name);
            add(&name.clone(), Pick::Role { id, name });
        }
        if all {
            add("everyone", Pick::Everyone("everyone"));
            add("here", Pick::Everyone("here"));
        }
    }
    hits.sort_by_key(|a| (a.0, a.1));
    hits.into_iter().take(max).map(|h| h.2).collect()
}

/// Text channels of the open guild for `#query`, ranked.
pub fn channel_suggestions(store: &Store, open: u64, query: &str, max: usize) -> Vec<Pick> {
    let Some(guild) = store.channel_ref(open).and_then(|c| c.guild) else {
        return Vec::new();
    };
    let Some(g) = store.guilds().iter().find(|g| g.id == guild) else {
        return Vec::new();
    };
    let mut hits: Vec<(u8, i32, Pick)> = g
        .channels
        .iter()
        .filter(|c| is_openable(c.kind) && store.channel_visible(c.id))
        .filter_map(|c| {
            let name = display_line(&c.name);
            compose::rank(query, &name).map(|r| (r, c.position, Pick::Channel { id: c.id, name }))
        })
        .collect();
    hits.sort_by_key(|a| (a.0, a.1));
    hits.into_iter().take(max).map(|h| h.2).collect()
}

/// Emoji for `query`: the open guild's custom ones, then the built-in.
pub fn emoji_suggestions(store: &Store, open: Option<u64>, query: &str, max: usize) -> Vec<Pick> {
    let guild = open
        .and_then(|ch| store.channel_ref(ch))
        .and_then(|c| c.guild);
    let mut custom: Vec<(u8, Pick)> = guild
        .map(|g| guild_emojis(store, g))
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(id, name, animated)| {
            compose::rank(query, &name).map(|r| (r, Pick::Custom { id, name, animated }))
        })
        .collect();
    custom.sort_by_key(|c| c.0);
    let mut out: Vec<Pick> = custom.into_iter().map(|c| c.1).take(max).collect();
    let room = max.saturating_sub(out.len());
    out.extend(
        compose::emoji_matches(query, room)
            .into_iter()
            .map(Pick::Unicode),
    );
    out
}

fn emoji_image_req(id: u64, scale: f32) -> Option<ImageReq> {
    emoji_req_side(id, PICKER_EMOJI_SIDE, scale)
}

impl Controller {
    fn pick_item(
        &self,
        p: &Pick,
        img: &mut dyn FnMut(&ImageKey) -> Option<slint::Image>,
    ) -> SuggestItem {
        match p {
            Pick::Text(word) => SuggestItem {
                kind: "word".into(),
                label: (*word).into(),
                insert: match *word {
                    "/encuesta" => t!("Pregunta | Sí | No · 24 h"),
                    "/encuesta+" => t!("Varias respuestas · 24 h"),
                    _ => t!("Completar con Tab"),
                }
                .into(),
                ..Default::default()
            },
            Pick::Role { name, .. } => SuggestItem {
                kind: "role".into(),
                label: name.as_str().into(),
                detail: t!("Rol").into(),
                insert: SharedString::new(),
                image: slint::Image::default(),
            },
            Pick::Everyone(what) => SuggestItem {
                kind: "role".into(),
                label: (*what).into(),
                detail: if *what == "here" {
                    t!("Avisa a los conectados")
                } else {
                    t!("Avisa a todo el servidor")
                }
                .into(),
                insert: SharedString::new(),
                image: slint::Image::default(),
            },
            Pick::User {
                id,
                name,
                username,
                avatar,
            } => SuggestItem {
                kind: "user".into(),
                label: name.as_str().into(),
                detail: initials(name).chars().take(2).collect::<String>().into(),
                insert: if username == name { "" } else { username }.into(),
                image: avatar
                    .as_deref()
                    .and_then(|h| {
                        voice_avatar_req(
                            *id,
                            h,
                            super::visual::list(SUGGEST_AVATAR_SIDE),
                            self.scale(),
                        )
                    })
                    .and_then(|r| img(&r.key))
                    .unwrap_or_default(),
            },
            Pick::Channel { name, .. } => SuggestItem {
                kind: "channel".into(),
                label: name.as_str().into(),
                detail: SharedString::new(),
                insert: SharedString::new(),
                image: slint::Image::default(),
            },
            Pick::Unicode(e) => SuggestItem {
                kind: "emoji".into(),
                label: (*e).into(),
                detail: compose::emoji_index()
                    .iter()
                    .find(|x| x.0 == *e)
                    .and_then(|x| x.1.split(' ').next())
                    .map(|w| format!(":{w}:"))
                    .unwrap_or_default()
                    .into(),
                insert: SharedString::new(),
                image: slint::Image::default(),
            },
            Pick::Custom { id, name, .. } => SuggestItem {
                kind: "emoji-img".into(),
                label: format!(":{name}:").into(),
                detail: t!("de este servidor").into(),
                insert: SharedString::new(),
                image: emoji_image_req(*id, self.scale())
                    .and_then(|r| img(&r.key))
                    .unwrap_or_default(),
            },
        }
    }

    /// Pictures for the custom emoji in `picks`: asked for, and noted so
    /// the lists are rebuilt when they arrive.
    fn pick_images(&self, picks: &[Pick]) -> Vec<SuggestItem> {
        let scale = self.scale();
        let reqs: Vec<ImageReq> = picks
            .iter()
            .filter_map(|p| match p {
                Pick::Custom { id, .. } => emoji_image_req(*id, scale),
                Pick::User {
                    id,
                    avatar: Some(h),
                    ..
                } => voice_avatar_req(*id, h, super::visual::list(SUGGEST_AVATAR_SIDE), scale),
                _ => None,
            })
            .collect();
        let items = {
            let mut cache = self.images.borrow_mut();
            let mut img = |k: &ImageKey| cache.get(k).map(|px| px.image());
            picks.iter().map(|p| self.pick_item(p, &mut img)).collect()
        };
        let missing: Vec<ImageReq> = {
            let cache = self.images.borrow();
            reqs.into_iter()
                .filter(|r| !cache.contains(&r.key))
                .collect()
        };
        if !missing.is_empty() {
            self.request(missing);
        }
        items
    }

    /// The editor changed (or its cursor moved): suggestions for the word
    /// at the cursor, or none.
    pub(super) fn composer_query(&self, text: &str, cursor: usize) {
        let open = self.state.borrow().open;
        let word = open.and_then(|_| compose::word_at(text, cursor));
        let mut start = word.as_ref().map(|w| w.start);
        let picks = match (&word, open) {
            (Some(w), Some(ch)) => {
                let s = lock(&self.store);
                match w.trigger {
                    Trigger::At => user_suggestions(&s, ch, &w.query, MAX_SUGGESTIONS),
                    Trigger::Hash => channel_suggestions(&s, ch, &w.query, MAX_SUGGESTIONS),
                    Trigger::Colon => emoji_suggestions(&s, Some(ch), &w.query, MAX_SUGGESTIONS),
                }
            }
            (None, Some(_))
                if cursor == text.len()
                    && text.starts_with('/')
                    && "/encuesta".starts_with(text) =>
            {
                start = Some(0);
                vec![Pick::Text("/encuesta"), Pick::Text("/encuesta+")]
            }
            (None, Some(_)) if cursor == text.len() && text.len() >= 3 => {
                let prefs = crate::spell::get();
                let lang = if prefs.lang.is_empty() || prefs.lang == crate::spell::ALL {
                    dl_core::idioma::actual().carpeta()
                } else {
                    prefs.lang.as_str()
                };
                if prefs.on
                    && let Some((pos, list)) = crate::spell::completions(text, lang)
                {
                    start = Some(pos);
                    list.into_iter().map(Pick::Text).collect()
                } else {
                    Vec::new()
                }
            }
            _ => Vec::new(),
        };
        let unchanged = {
            let st = self.state.borrow();
            st.suggest.picks == picks && st.suggest.start == start
        };
        if unchanged {
            return;
        }
        let items = self.pick_images(&picks);
        // `@name` in a server: ask Discord for members too (people not in
        // the cached messages), once typing pauses.
        let search = match (&word, open) {
            (Some(w), Some(ch)) if w.trigger == Trigger::At => lock(&self.store)
                .channel_ref(ch)
                .and_then(|c| c.guild)
                .map(|g| (w.query.clone(), g)),
            _ => None,
        };
        {
            let mut st = self.state.borrow_mut();
            st.suggest.picks = picks;
            st.suggest.start = start;
        }
        self.window.set_suggest_index(0);
        sync_model(&self.suggest_model, items);
        if let Some((query, guild)) = search {
            self.schedule_search(super::people::SearchFor::Mention, query, vec![guild]);
        }
    }

    /// Members found by the server search for the `@` word being typed.
    pub(super) fn add_mention_results(&self, found: Vec<Pick>) {
        let picks = {
            let mut st = self.state.borrow_mut();
            if st.suggest.start.is_none() || matches!(st.suggest.picks.first(), Some(Pick::Text(_)))
            {
                return;
            }
            let before = st.suggest.picks.len();
            for p in found {
                if st.suggest.picks.len() >= MAX_SUGGESTIONS {
                    break;
                }
                let dup = st.suggest.picks.iter().any(|x| match (x, &p) {
                    (Pick::User { id: a, .. }, Pick::User { id: b, .. }) => a == b,
                    _ => false,
                });
                if !dup {
                    st.suggest.picks.push(p);
                }
            }
            if st.suggest.picks.len() == before {
                return;
            }
            st.suggest.picks.clone()
        };
        let items = self.pick_images(&picks);
        sync_model(&self.suggest_model, items);
    }

    pub(super) fn clear_suggestions(&self) {
        let had = {
            let mut st = self.state.borrow_mut();
            st.suggest.start = None;
            !std::mem::take(&mut st.suggest.picks).is_empty()
        };
        if had {
            self.suggest_model.set_vec(Vec::new());
        }
    }

    /// Suggestion `index` chosen: replaces the word in `text` and returns
    /// the new cursor (byte offset); the editor's text is set here.
    pub(super) fn accept_suggestion(&self, index: usize, text: &str, cursor: usize) -> usize {
        let (pick, start) = {
            let st = self.state.borrow();
            (st.suggest.picks.get(index).cloned(), st.suggest.start)
        };
        let (Some(pick), Some(start)) = (pick, start) else {
            return cursor;
        };
        if matches!(pick, Pick::Custom { .. } | Pick::Unicode(_)) {
            super::selector::remember(&pick);
        }
        let (shown, token) = pick.editor_text();
        if let Some(token) = token {
            self.state.borrow_mut().mentions.add(&shown, &token);
        }
        let (new, pos) = compose::complete(text, start, cursor, &shown);
        self.clear_suggestions();
        self.set_draft(new);
        pos
    }

    /// An emoji picture arrived: the open suggestions are redrawn.
    pub(super) fn refresh_pick_images(&self) {
        let picks = {
            let st = self.state.borrow();
            let has = st
                .suggest
                .picks
                .iter()
                .any(|p| matches!(p, Pick::Custom { .. } | Pick::User { .. }));
            has.then(|| st.suggest.picks.clone())
        };
        if let Some(p) = picks {
            let items = self.pick_images(&p);
            sync_model(&self.suggest_model, items);
        }
    }
}

/// The editor's open suggestions: what they are and where the word starts.
#[derive(Default)]
pub struct Suggest {
    pub picks: Vec<Pick>,
    pub start: Option<usize>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> Store {
        let mut s = Store::new();
        let ready = serde_json::json!({
            "v": 9, "session_id": "s", "resume_gateway_url": "wss://x",
            "user": {"id": "1", "username": "yo"},
            "guilds": [{
                "id": "10", "name": "G",
                "channels": [
                    {"id": "11", "type": 0, "name": "general", "position": 0},
                    {"id": "12", "type": 0, "name": "gaming", "position": 1},
                    {"id": "13", "type": 2, "name": "Voz", "position": 2}
                ]
            }],
            "private_channels": [{
                "id": "20", "type": 1,
                "recipients": [{"id": "2", "username": "ana", "global_name": "Ana María", "avatar": "abc"}]
            }]
        });
        let raw = serde_json::value::to_raw_value(&ready).unwrap();
        s.apply_ready(&raw).unwrap();
        s
    }

    #[test]
    fn channels_are_text_ones_of_the_open_guild() {
        let s = store();
        let got = channel_suggestions(&s, 11, "ga", 8);
        assert_eq!(
            got,
            vec![Pick::Channel {
                id: 12,
                name: "gaming".into()
            }]
        );
        assert_eq!(channel_suggestions(&s, 11, "", 8).len(), 2);
        // A DM has no channels to mention.
        assert!(channel_suggestions(&s, 20, "", 8).is_empty());
    }

    #[test]
    fn dm_partner_is_suggested() {
        let s = store();
        let got = user_suggestions(&s, 20, "mar", 8);
        assert_eq!(
            got,
            vec![Pick::User {
                id: 2,
                name: "Ana María".into(),
                username: "ana".into(),
                avatar: Some("abc".into()),
            }]
        );
        // Los nombres de usuario también sirven.
        assert_eq!(user_suggestions(&s, 20, "ana", 8).len(), 1);
        assert!(user_suggestions(&s, 20, "zz", 8).is_empty());
    }

    #[test]
    fn picks_turn_into_discord_syntax() {
        let custom = Pick::Custom {
            id: 9,
            name: "gato".into(),
            animated: true,
        };
        assert_eq!(custom.reaction_key().unwrap(), "gato:9");
        assert_eq!(
            custom.editor_text(),
            (":gato:".to_owned(), Some("<a:gato:9>".to_owned()))
        );
        assert_eq!(Pick::Unicode("🔥").reaction_key().unwrap(), "🔥");
        assert_eq!(
            Pick::User {
                id: 2,
                name: "Ana".into(),
                username: "ana".into(),
                avatar: None,
            }
            .editor_text(),
            ("@Ana".to_owned(), Some("<@2>".to_owned()))
        );
        let role = Pick::Role {
            id: 7,
            name: "Mods".into(),
        };
        assert_eq!(
            role.editor_text(),
            ("@Mods".to_owned(), Some("<@&7>".to_owned()))
        );
        assert_eq!(
            Pick::Everyone("here").editor_text(),
            ("@here".to_owned(), None)
        );
    }

    #[test]
    fn everyone_in_a_group_can_be_named() {
        let mut s = Store::new();
        let ready = serde_json::json!({
            "v": 9, "session_id": "s", "resume_gateway_url": "wss://x",
            "user": {"id": "1", "username": "yo"}, "guilds": [],
            "private_channels": [{"id": "20", "type": 3, "recipients": [
                {"id": "2", "username": "ana"},
                {"id": "3", "username": "pickle", "global_name": "\u{3164}"}
            ]}]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        let names: Vec<String> = user_suggestions(&s, 20, "", 8)
            .iter()
            .map(|p| p.editor_text().0)
            .collect();
        // Un nombre invisible deja ver el de usuario; sin @everyone en un MD.
        assert_eq!(names, ["@ana", "@pickle"]);
    }
}
