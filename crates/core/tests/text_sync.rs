use dl_core::gateway::protocol;
use dl_core::model::Message;
use dl_core::notify_rules::NotifyContext;
use dl_core::rest::{self, Method};
use dl_core::store::{self, Ack, Change, OpenResult, Store};
use serde_json::{Value, json, value::to_raw_value};
use std::time::Instant;

fn ready() -> Value {
    json!({
        "user":{"id":1,"username":"me"}, "session_id":"s", "resume_gateway_url":"wss://x.invalid",
        "guilds":[{"id":9,"default_message_notifications":0,
            "channels":[{"id":3,"type":4},{"id":4,"type":0,"parent_id":3}],
            "threads":[{"id":5,"type":11,"parent_id":4,"name":"Hilo"}],
            "emojis":[{"id":"32","name":"same","animated":true},{"id":"33","name":"same"},
                {"id":"34","name":"bad:1"},{"id":"35","name":"gone","available":false}]
        }],
        "private_channels":[{"id":7,"type":1,"name":"Ana","last_message_id":20},
                            {"id":8,"type":1,"name":"Sol","last_message_id":30}]
    })
}

fn load(data: Value) -> Store {
    let mut s = Store::new();
    s.apply_ready(&to_raw_value(&data).unwrap()).unwrap();
    s
}

fn event(s: &mut Store, kind: &str, data: Value) -> Option<Change> {
    s.apply_dispatch(kind, &to_raw_value(&data).unwrap())
        .unwrap()
}

fn message(id: u64) -> Value {
    json!({"id":id,"channel_id":5,"guild_id":9,"author":{"id":2,"username":"ana"},"content":"hola"})
}

fn page(first: u64, last: u64) -> Vec<Message> {
    let rows: Vec<_> = (first..=last).rev().map(message).collect();
    store::parse_messages(&serde_json::to_vec(&rows).unwrap(), 1).unwrap()
}

#[test]
fn offline_ready_swap_and_snapshots_survive_mutations() {
    let mut s = load(ready());
    s.open_channel(7);
    let dms = s.dms_snapshot();
    let old = s.messages_snapshot(7);
    event(
        &mut s,
        "MESSAGE_CREATE",
        json!({"channel_id":7,"id":40,"author":{"id":2,"username":"ana"}}),
    );
    assert_eq!(s.dm(7).unwrap().last_message_id, Some(40));
    assert_eq!(s.dms()[0].id, 7);
    assert_eq!(dms[0].id, 8);
    assert!(old.is_empty());
    let msgs = s.messages_snapshot(7);
    event(&mut s, "CHANNEL_DELETE", json!({"id":7,"type":1}));
    assert!(s.dm(7).is_none());
    assert_eq!(s.dm(8).unwrap().name, "Sol");
    let (next, _) = Store::prepare_ready(&to_raw_value(&ready()).unwrap()).unwrap();
    let previous = s.replace_ready(next);
    assert_eq!(previous.epoch(), 1);
    assert_eq!(s.epoch(), 2);
    assert_eq!(s.dm(7).unwrap().last_message_id, Some(20));
    assert_eq!(msgs[0].id, 40);
}

#[test]
fn dm_creation_returns_openable_channel_and_is_safe_to_replay() {
    let req = rest::create_dm(42);
    assert_eq!(req.method, Method::Post);
    assert_eq!(req.path, "/users/@me/channels");
    assert_eq!(req.route.channel(), "");
    assert_eq!(
        serde_json::from_str::<Value>(&req.body.unwrap()).unwrap(),
        json!({"recipients":["42"]})
    );
    let mut s = load(ready());
    let response = br#"{"id":"12","type":1,"recipients":[{"id":"42","username":"Luis"}]}"#;
    for _ in 0..2 {
        assert_eq!(s.apply_dm(response).unwrap(), Some(12));
    }
    assert_eq!(s.dm(12).unwrap().name, "Luis");
    assert_eq!(s.dms().len(), 3);
    assert_eq!(s.apply_dm(br#"{"id":"4","type":0}"#).unwrap(), None);
    assert!(s.dm(4).is_none());
}

#[test]
fn member_search_separates_voice_requests_and_rejects_stale_results() {
    assert!(protocol::search_guild_members(9, "  ", 77).is_none());
    let frame = protocol::search_guild_members(9, "  Lu  ", 77).unwrap();
    let v: Value = serde_json::from_str(&frame).unwrap();
    assert_eq!(
        v,
        json!({"op":8,"d":{"guild_id":"9","query":"Lu","limit":25,"presences":false,"nonce":"search-77"}})
    );
    let mut rows = vec![
        json!(null),
        json!({"nick":"Lucho","user":{"id":"42","username":"Luis"}}),
    ];
    rows.extend((1..100).map(|id| json!({"user":{"id":id,"username":"Lu"}})));
    let data = to_raw_value(&json!({"guild_id":"9","nonce":"search-77","members":rows})).unwrap();
    assert!(store::parse_member_search(&data, 9, 76).unwrap().is_empty());
    assert!(store::parse_member_search(&data, 8, 77).unwrap().is_empty());
    let members = store::parse_member_search(&data, 9, 77).unwrap();
    assert_eq!(members.len(), 24);
    assert_eq!(members[0].user.id, 42);
    assert_eq!(members[0].nick.as_deref(), Some("Lucho"));
    assert!(protocol::search_guild_members(9, &"é".repeat(101), 1).is_none());
}

#[test]
fn window_slides_both_ways_without_mixing_live_messages_or_stale_pages() {
    let req = rest::get_messages_after(5, 350);
    assert_eq!(req.path, "/channels/5/messages?limit=50&after=350");
    assert_eq!(req.route, rest::get_messages(5, Some(350)).route);
    let mut s = load(ready());
    s.open_channel(5);
    s.insert_history(5, page(351, 400));
    assert_eq!(s.insert_before(5, 351, page(251, 350)), 100);
    assert_eq!(s.insert_before(5, 251, page(201, 250)), 50);
    assert_eq!(s.insert_before(5, 201, page(151, 203)), 50);
    assert_eq!(s.insert_before(5, 201, page(101, 150)), 0);
    assert!(s.has_newer(5));
    event(&mut s, "MESSAGE_CREATE", message(401));
    assert_eq!(s.messages(5).len(), 200);
    assert_eq!(s.messages(5)[0].id, 151);
    assert_eq!(s.messages(5)[199].id, 350);
    let mut newer = page(349, 400);
    newer.reverse();
    newer.push(newer[2].clone());
    assert_eq!(s.insert_after(5, 350, newer), 50);
    assert!(s.has_newer(5));
    assert_eq!(s.insert_after(5, 400, page(401, 401)), 1);
    assert!(!s.has_newer(5));
    assert_eq!(s.messages(5)[0].id, 202);
    event(&mut s, "MESSAGE_CREATE", message(402));
    assert_eq!(s.messages(5).len(), 200);
    assert!(s.messages(5).windows(2).all(|w| w[0].id + 1 == w[1].id));
    s.insert_before(5, 203, page(103, 202));
    s.open_channel(7);
    assert_eq!(s.insert_before(5, 103, page(3, 102)), 0);
    assert!(s.messages(5).len() <= 50);
    assert_eq!(s.open_channel(5), OpenResult::NeedsHistory);
}

#[test]
fn visible_ack_never_uses_the_unseen_tail() {
    let mut s = load(ready());
    s.open_channel(5);
    event(&mut s, "MESSAGE_CREATE", message(10));
    let mut later = message(20);
    later["mentions"] = json!([{"id":1}]);
    event(&mut s, "MESSAGE_CREATE", later);
    let now = Instant::now();
    assert_eq!(s.plan_ack_visible(5, 17, now), Ack::No);
    assert_eq!(s.plan_ack_visible(5, 10, now), Ack::Now(10));
    s.mark_read(5, 10);
    assert_eq!(s.mention_count(5), 1);
    assert_eq!(s.plan_ack_visible(5, 10, now), Ack::No);
    s.open_channel(7);
    assert_eq!(s.plan_ack_visible(5, 20, now), Ack::No);
}

#[test]
fn thread_inherits_category_mute_and_closest_level() {
    let mut data = ready();
    data["user_guild_settings"] =
        json!([{"guild_id":9,"channel_overrides":[{"channel_id":3,"muted":true}]}]);
    let mut s = load(data);
    event(&mut s, "MESSAGE_CREATE", message(10));
    let (mut m, _) = s.take_incoming().unwrap();
    let cx = NotifyContext {
        me: 1,
        guild: Some(9),
        ..Default::default()
    };
    assert!(!s.should_notify(&m, cx));
    assert_eq!(s.guild_unread(9, 0), (false, 0));
    m.mentions.user = true;
    assert!(s.should_notify(&m, cx));
    event(
        &mut s,
        "USER_GUILD_SETTINGS_UPDATE",
        json!({"guild_id":9,"channel_overrides":[
        {"channel_id":3,"message_notifications":0},{"channel_id":4,"message_notifications":2}]}),
    );
    assert!(!s.should_notify(&m, cx));
    event(
        &mut s,
        "USER_GUILD_SETTINGS_UPDATE",
        json!({"guild_id":9,"channel_overrides":[
        {"channel_id":4,"message_notifications":2},{"channel_id":5,"message_notifications":0}]}),
    );
    m.mentions.user = false;
    assert!(s.should_notify(&m, cx));
}

#[test]
fn emoji_lists_preserve_ids_and_follow_guild_lifetime() {
    let mut s = load(ready());
    let list = s.guild_emojis(9);
    assert_eq!(list.len(), 2);
    assert_eq!(
        (list[0].id, list[0].name.as_str(), list[0].animated),
        (32, "same", true)
    );
    assert_eq!(list[1].id, 33);
    assert!(s.guild_emojis(42).is_empty());
    let emojis: Vec<_> = (1..=800).map(|id| json!({"id":id,"name":"ok"})).collect();
    assert_eq!(
        event(
            &mut s,
            "GUILD_EMOJIS_UPDATE",
            json!({"guild_id":9,"emojis":emojis})
        ),
        Some(Change::Guilds)
    );
    assert_eq!(s.guild_emojis(9).len(), 500);
    event(&mut s, "GUILD_DELETE", json!({"id":9}));
    assert!(s.guild_emojis(9).is_empty());
}

#[test]
fn rest_send_edit_react_and_delete_converge_with_gateway() {
    let mut s = load(ready());
    s.open_channel(5);
    let mut sent = message(100);
    sent["author"]["id"] = json!(1);
    let bytes = serde_json::to_vec(&sent).unwrap();
    assert_eq!(
        s.reconcile_message(5, None, &bytes).unwrap(),
        Some(Change::Messages(5))
    );
    assert!(s.take_incoming().is_none());
    let edit = br#"{"id":100,"channel_id":5,"content":"editado","edited_timestamp":"t"}"#;
    assert_eq!(s.reconcile_message(5, Some(101), edit).unwrap(), None);
    assert_eq!(
        s.reconcile_message(5, Some(100), edit).unwrap(),
        Some(Change::Messages(5))
    );
    event(&mut s, "MESSAGE_CREATE", sent.clone());
    s.reconcile_message(5, None, &bytes).unwrap();
    assert_eq!(s.messages(5).len(), 1);
    assert_eq!(s.messages(5)[0].content, "editado");
    assert_eq!(
        s.set_own_reaction(5, 100, "same:42", true),
        Some(Change::Messages(5))
    );
    event(
        &mut s,
        "MESSAGE_REACTION_ADD",
        json!({"channel_id":5,"message_id":100,"user_id":1,"emoji":{"id":42,"name":"same"}}),
    );
    assert_eq!(s.messages(5)[0].reactions[0].count, 1);
    assert_eq!(
        s.clear_reactions(5, 100, Some("renamed:42")),
        Some(Change::Messages(5))
    );
    assert_eq!(s.remove_message(5, 100), Some(Change::Messages(5)));
    event(&mut s, "MESSAGE_CREATE", sent);
    s.reconcile_message(5, None, &bytes).unwrap();
    assert!(s.messages(5).is_empty());
    event(&mut s, "MESSAGE_CREATE", message(101));
    s.invalidate_history(5);
    assert_eq!(s.open_channel(5), OpenResult::NeedsHistory);
}

#[test]
fn supplemental_does_not_empty_voice_on_missing_fields() {
    let mut data = ready();
    data["guilds"][0]["voice_states"] = json!([{"user_id":2,"channel_id":6}]);
    let mut s = load(data);
    assert_eq!(s.voice().guild_len(9), 1);
    assert_eq!(
        event(&mut s, "READY_SUPPLEMENTAL", json!({"guilds":[{"id":9}]})),
        Some(Change::Guilds)
    );
    assert_eq!(s.voice().guild_len(9), 1);
    assert_eq!(
        event(
            &mut s,
            "READY_SUPPLEMENTAL",
            json!({"guilds":[{"id":9,"voice_states":[]}]})
        ),
        Some(Change::Guilds)
    );
    assert_eq!(s.voice().guild_len(9), 0);
}

#[test]
fn search_reply_cannot_consume_an_outstanding_voice_lookup() {
    let mut s = load(ready());
    event(
        &mut s,
        "VOICE_STATE_UPDATE",
        json!({"guild_id":9,"user_id":2,"channel_id":6}),
    );
    assert_eq!(s.take_member_requests(Instant::now()), [(9, vec![2])]);
    let mut chunk =
        json!({"guild_id":9,"nonce":"search-1","members":[{"user":{"id":2,"username":"ana"}}]});
    assert_eq!(event(&mut s, "GUILD_MEMBERS_CHUNK", chunk.clone()), None);
    chunk["nonce"] = json!("1234567890abcdef");
    chunk["members"][0]["nick"] = json!("Ani");
    assert_eq!(
        event(&mut s, "GUILD_MEMBERS_CHUNK", chunk),
        Some(Change::Channels(9))
    );
    assert_eq!(s.user_display(9, 2).unwrap().0, "Ani");
}

#[test]
fn invalidation_discards_old_rows_but_keeps_new_live_edits_during_fetch() {
    let mut s = load(ready());
    s.open_channel(5);
    s.insert_history(5, page(10, 20));
    s.invalidate_history(5);
    assert_eq!(s.open_channel(5), OpenResult::NeedsHistory);
    s.insert_history(5, vec![]);
    assert!(s.messages(5).is_empty());
    event(&mut s, "MESSAGE_CREATE", message(22));
    event(
        &mut s,
        "MESSAGE_UPDATE",
        json!({"channel_id":5,"id":22,"content":"nuevo","edited_timestamp":"t"}),
    );
    s.insert_history(5, page(21, 22));
    assert_eq!(s.messages(5)[1].content, "nuevo");
}

#[test]
fn removed_newest_message_cannot_leave_the_window_stuck() {
    let mut s = load(ready());
    s.open_channel(5);
    s.insert_history(5, page(201, 250));
    s.insert_before(5, 201, page(101, 200));
    s.insert_before(5, 101, page(1, 100));
    assert!(s.has_newer(5));
    s.remove_message(5, 250);
    s.insert_after(5, 200, page(201, 250));
    assert_eq!(s.messages(5).last().unwrap().id, 249);
    assert_eq!(s.insert_after(5, 249, vec![]), 0);
    assert!(!s.has_newer(5));
    event(&mut s, "MESSAGE_CREATE", message(251));
    assert_eq!(s.messages(5).last().unwrap().id, 251);
}

#[test]
fn settings_null_and_partial_updates_do_not_silently_unmute() {
    let mut data = ready();
    data["user_guild_settings"] = json!([{"guild_id":9,"muted":true,
        "channel_overrides":[{"channel_id":4,"muted":true}]}]);
    let mut s = load(data.clone());
    event(
        &mut s,
        "USER_GUILD_SETTINGS_UPDATE",
        json!({"guild_id":9,"suppress_roles":true}),
    );
    let gs = s.settings().guild(Some(9)).unwrap();
    assert!(gs.mute.muted && gs.suppress_roles && gs.channel(4).unwrap().mute.muted);
    data["user_guild_settings"] = Value::Null;
    s.apply_ready(&to_raw_value(&data).unwrap()).unwrap();
    assert!(s.settings().unreadable);
    assert!(s.settings().guild(Some(9)).unwrap().mute.muted);
    data["user"]["id"] = json!(99);
    s.apply_ready(&to_raw_value(&data).unwrap()).unwrap();
    assert!(s.settings().guilds.is_empty());
}

#[test]
fn delayed_ack_with_many_subsequent_mentions_preserves_the_whole_burst() {
    let mut s = load(ready());
    for id in 21..=90 {
        event(
            &mut s,
            "MESSAGE_CREATE",
            json!({"id":id,"channel_id":7,"author":{"id":2,"username":"ana"}}),
        );
        if id == 21 {
            assert_eq!(s.plan_ack(7, Instant::now()), Ack::Now(21));
        }
    }
    s.mark_read(7, 21);
    assert_eq!(s.mention_count(7), 69);
    event(
        &mut s,
        "MESSAGE_ACK",
        json!({"channel_id":7,"message_id":21,"mention_count":0}),
    );
    assert_eq!(s.mention_count(7), 69);
    s.mark_read(7, 90);
    assert_eq!(s.mention_count(7), 0);
}
