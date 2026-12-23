//! «Nuevo mensaje directo» (feature 3), member search by name for the
//! dialog and for `@` completion, and the history window's newer pages
//! (feature 7).

use super::picker::Pick;
use super::*;
use crate::SuggestItem;

/// Waits this long after the last keystroke before asking Discord (op 8
/// shares the gateway's send budget).
const SEARCH_DELAY: Duration = Duration::from_millis(350);
/// Shortest query searched on the servers.
const MIN_SEARCH: usize = 2;
/// People listed at most in the dialog.
const MAX_PEOPLE: usize = 25;
/// Avatar side in the dialog.
const PEOPLE_AVATAR_SIDE: u32 = 32;

/// Somebody the dialog offers.
#[derive(Debug, Clone, PartialEq)]
pub struct Person {
    pub id: u64,
    pub name: String,
    pub avatar: Option<CompactString>,
    /// «Mensaje directo» or the server it was found in.
    pub from: String,
}

/// Who asked the open member search.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchFor {
    #[default]
    Nobody,
    People,
    Mention,
}

#[derive(Default)]
pub struct People {
    pub open: bool,
    pub query: String,
    pub list: Vec<Person>,
    pub seq: u64,
    pub for_: SearchFor,
    pub searching: bool,
}

/// People known without asking Discord: the other side of each DM and the
/// authors of the cached messages of `open`, filtered by `query`.
pub fn known_people(store: &Store, open: Option<u64>, query: &str) -> Vec<Person> {
    let me = store.me().id;
    let mut out: Vec<(u8, usize, Person)> = Vec::new();
    let mut seen = vec![me];
    for (i, dm) in store.dms().iter().enumerate() {
        // Id 0: el icono de un grupo.
        let Some((id, hash)) = dm.dm_avatar().filter(|a| a.0 != 0) else {
            continue;
        };
        if seen.contains(id) {
            continue;
        }
        seen.push(*id);
        let name = display_line(&dm.name);
        if let Some(r) = crate::compose::rank(query, &name) {
            out.push((
                r,
                i,
                Person {
                    id: *id,
                    name,
                    avatar: Some(hash.clone()),
                    from: t!("Mensaje directo").into(),
                },
            ));
        }
    }
    if let Some(ch) = open {
        let guild = store.channel_ref(ch).and_then(|c| c.guild);
        for (i, m) in store.messages(ch).iter().rev().enumerate() {
            if seen.contains(&m.author.id) {
                continue;
            }
            seen.push(m.author.id);
            let (name, avatar) = store.user_look(guild, &m.author);
            let name = display_line(&name);
            if let Some(r) = crate::compose::rank(query, &name) {
                out.push((
                    r,
                    1000 + i,
                    Person {
                        id: m.author.id,
                        name,
                        avatar,
                        from: t!("De esta conversación").into(),
                    },
                ));
            }
        }
    }
    out.sort_by_key(|a| (a.0, a.1));
    out.into_iter().take(MAX_PEOPLE).map(|p| p.2).collect()
}

/// Adds search results to `list`, skipping people already there; bounded.
pub fn merge_people(list: &mut Vec<Person>, found: Vec<Person>) -> bool {
    let before = list.len();
    for p in found {
        if list.len() >= MAX_PEOPLE {
            break;
        }
        if !list.iter().any(|x| x.id == p.id) {
            list.push(p);
        }
    }
    list.len() != before
}

impl Controller {
    pub(super) fn open_people(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.people = People {
                open: true,
                ..People::default()
            };
        }
        self.window.set_people_query(SharedString::new());
        self.people_search("");
        self.window.set_people_open(true);
    }

    pub(super) fn close_people(&self) {
        self.window.set_people_open(false);
        self.search_timer.stop();
        self.state.borrow_mut().people = People::default();
        self.people_model.set_vec(Vec::new());
        self.window.set_people_searching(false);
    }

    pub(super) fn people_search(&self, query: &str) {
        let query = query.trim().to_owned();
        let list = {
            let s = lock(&self.store);
            let open = self.state.borrow().open;
            known_people(&s, open, &query)
        };
        {
            let mut st = self.state.borrow_mut();
            st.people.query = query.clone();
            st.people.list = list;
        }
        self.refresh_people();
        let guilds: Vec<u64> = lock(&self.store)
            .guilds()
            .iter()
            .take(crate::net::MAX_SEARCH_GUILDS)
            .map(|g| g.id)
            .collect();
        self.schedule_search(SearchFor::People, query, guilds);
    }

    /// Asks Discord for members named `query` once typing pauses.
    pub(super) fn schedule_search(&self, for_: SearchFor, query: String, guilds: Vec<u64>) {
        self.search_timer.stop();
        if query.chars().count() < MIN_SEARCH || guilds.is_empty() {
            if for_ == SearchFor::People {
                self.window.set_people_searching(false);
            }
            return;
        }
        if for_ == SearchFor::People {
            self.window.set_people_searching(true);
        }
        let generation = self.generation;
        self.search_timer
            .start(TimerMode::SingleShot, SEARCH_DELAY, move || {
                let Some(c) = current().filter(|c| c.generation == generation) else {
                    return;
                };
                let seq = {
                    let mut st = c.state.borrow_mut();
                    st.people.seq += 1;
                    st.people.for_ = for_;
                    st.people.searching = true;
                    st.people.seq
                };
                let sent = c.commands.try_send(UiCommand::SearchMembers {
                    seq,
                    query: query.clone(),
                    guilds: guilds.clone(),
                });
                if sent.is_err() || for_ != SearchFor::People {
                    c.window.set_people_searching(false);
                }
                // No answer (nobody matches): stop showing «Buscando…».
                let generation = c.generation;
                slint::Timer::single_shot(Duration::from_secs(3), move || {
                    if let Some(c) = current().filter(|c| c.generation == generation)
                        && c.state.borrow().people.seq == seq
                    {
                        c.window.set_people_searching(false);
                    }
                });
            });
    }

    /// A search answered: into the dialog or the `@` suggestions.
    pub(super) fn members_found(
        &self,
        seq: u64,
        found: Vec<(u64, CompactString, Option<CompactString>)>,
    ) {
        let for_ = {
            let st = self.state.borrow();
            if st.people.seq != seq {
                return;
            }
            st.people.for_
        };
        let me = lock(&self.store).me().id;
        let people: Vec<Person> = found
            .into_iter()
            .filter(|f| f.0 != me)
            .map(|(id, name, avatar)| Person {
                id,
                name: display_line(&name),
                avatar,
                from: t!("De tus servidores").into(),
            })
            .collect();
        match for_ {
            SearchFor::People => {
                let changed = {
                    let mut st = self.state.borrow_mut();
                    st.people.open && merge_people(&mut st.people.list, people)
                };
                self.window.set_people_searching(false);
                if changed {
                    self.refresh_people();
                }
            }
            SearchFor::Mention => {
                let picks: Vec<Pick> = people
                    .into_iter()
                    .map(|p| Pick::User {
                        id: p.id,
                        username: p.name.clone(),
                        name: p.name,
                        avatar: p.avatar,
                    })
                    .collect();
                self.add_mention_results(picks);
            }
            SearchFor::Nobody => {}
        }
    }

    fn refresh_people(&self) {
        let scale = self.scale();
        let list = self.state.borrow().people.list.clone();
        let reqs: Vec<ImageReq> = list
            .iter()
            .filter_map(|p| {
                voice_avatar_req(
                    p.id,
                    p.avatar.as_deref()?,
                    super::visual::list(PEOPLE_AVATAR_SIDE),
                    scale,
                )
            })
            .collect();
        let items: Vec<SuggestItem> = {
            let mut cache = self.images.borrow_mut();
            list.iter()
                .map(|p| {
                    let image = p
                        .avatar
                        .as_deref()
                        .and_then(|h| {
                            voice_avatar_req(
                                p.id,
                                h,
                                super::visual::list(PEOPLE_AVATAR_SIDE),
                                scale,
                            )
                        })
                        .and_then(|r| cache.get(&r.key).map(|px| px.image()))
                        .unwrap_or_default();
                    SuggestItem {
                        kind: "user".into(),
                        label: p.name.as_str().into(),
                        detail: p.from.as_str().into(),
                        insert: initials(&p.name).chars().take(2).collect::<String>().into(),
                        image,
                    }
                })
                .collect()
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
        sync_model(&self.people_model, items);
    }

    /// Someone picked: open (or create) the DM with them.
    pub(super) fn people_chosen(&self, index: usize) {
        let person = self.state.borrow().people.list.get(index).cloned();
        let Some(p) = person else {
            return;
        };
        let existing = lock(&self.store)
            .dms()
            .iter()
            .find(|c| c.kind == ChannelKind::Dm && c.dm_avatar().is_some_and(|a| a.0 == p.id))
            .map(|c| c.id);
        self.close_people();
        match existing {
            Some(ch) => self.dm_opened(ch),
            None => {
                self.command(UiCommand::OpenDm(p.id));
            }
        }
    }

    /// The DM exists: show the DM list with it open.
    pub(super) fn dm_opened(&self, ch: u64) {
        super::space::leave(self);
        if self.state.borrow().selection != Some(Selection::Dms) {
            self.select_context(Selection::Dms);
        }
        self.state.borrow_mut().auto_open = None;
        self.open(ch);
        self.window.invoke_focus_composer();
        card::dm_opened(self, ch);
    }

    /// An avatar arrived: the dialog redraws if it shows people.
    pub(super) fn refresh_people_images(&self) {
        if self.state.borrow().people.open {
            self.refresh_people();
        }
    }

    /// «Ver mensajes más recientes».
    pub(super) fn load_newer(&self) {
        if let Some(ch) = self.state.borrow().open {
            self.command(UiCommand::LoadNewer(ch));
        }
    }

    /// Whether the open channel's window has newer pages to load.
    pub(super) fn refresh_has_newer(&self) {
        let open = self.state.borrow().open;
        let gap = open.is_some_and(|ch| lock(&self.store).has_newer(ch));
        self.window.set_has_newer(gap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(id: u64) -> Person {
        Person {
            id,
            name: format!("p{id}"),
            avatar: None,
            from: String::new(),
        }
    }

    #[test]
    fn merged_people_are_unique_and_bounded() {
        let mut list = vec![person(1)];
        assert!(merge_people(&mut list, vec![person(1), person(2)]));
        assert_eq!(list.iter().map(|p| p.id).collect::<Vec<_>>(), [1, 2]);
        assert!(!merge_people(&mut list, vec![person(2)]));
        merge_people(&mut list, (10..100).map(person).collect());
        assert_eq!(list.len(), MAX_PEOPLE);
    }

    #[test]
    fn dm_partners_are_known_people() {
        let mut s = Store::new();
        let ready = serde_json::json!({
            "user": {"id": "1", "username": "yo"}, "session_id": "s",
            "resume_gateway_url": "wss://x",
            "private_channels": [{
                "id": "20", "type": 1,
                "recipients": [{"id": "2", "username": "ana", "global_name": "Ana", "avatar": "h"}]
            }]
        });
        s.apply_ready(&serde_json::value::to_raw_value(&ready).unwrap())
            .unwrap();
        let got = known_people(&s, None, "an");
        assert_eq!(got.len(), 1);
        assert_eq!((got[0].id, got[0].name.as_str()), (2, "Ana"));
        assert!(known_people(&s, None, "zz").is_empty());
    }
}
