//! Network thread against local fakes: a zlib-stream gateway and a tiny
//! HTTP server. Never touches Discord or the real credential store.

use std::io::{Read, Write};
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use dl_core::store::Store;
use flate2::{Compress, Compression, FlushCompress};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;

use crate::bridge::{COMMAND_CAPACITY, UiCommand, UiUpdate};
use crate::net::{GATEWAY_QUERY, NetConfig, StopHandle, spawn_with};
use crate::token::Token;

const READY: &str = include_str!("../../core/tests/fixtures/ready_min.json");
const HELLO: &[u8] = br#"{"op":10,"d":{"heartbeat_interval":45000}}"#;
const TOKEN: &str = "fake-token-123";
const WAIT: Duration = Duration::from_secs(10);

fn deflate(c: &mut Compress, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 1024);
    c.compress_vec(data, &mut out, FlushCompress::Sync).unwrap();
    assert!(out.ends_with(&[0, 0, 0xFF, 0xFF]));
    out
}

#[derive(Clone, Copy)]
enum Script {
    Ready,
    Close4004,
}

/// Fake gateway accepting one connection. Returns its URL.
fn fake_gateway(script: Script) -> (String, JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let handle = std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut z = Compress::new(Compression::default(), true);
            ws.send(Message::binary(deflate(&mut z, HELLO)))
                .await
                .unwrap();
            loop {
                match ws.next().await {
                    Some(Ok(Message::Text(t))) => {
                        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                        if v["op"] == 2 {
                            assert_eq!(v["d"]["token"], TOKEN);
                            break;
                        }
                    }
                    Some(Ok(_)) => {}
                    _ => panic!("client left before IDENTIFY"),
                }
            }
            match script {
                Script::Ready => {
                    let frame = format!(r#"{{"op":0,"s":1,"t":"READY","d":{READY}}}"#);
                    ws.send(Message::binary(deflate(&mut z, frame.as_bytes())))
                        .await
                        .unwrap();
                }
                Script::Close4004 => {
                    let close = CloseFrame {
                        code: CloseCode::from(4004),
                        reason: "Authentication failed.".into(),
                    };
                    let _ = ws.close(Some(close)).await;
                }
            }
            // Drain until the client goes away.
            while let Some(Ok(_)) = ws.next().await {}
        });
    });
    (format!("ws://127.0.0.1:{port}{GATEWAY_QUERY}"), handle)
}

/// Fake HTTP server answering each connection with the next response.
/// Sends every request head (lowercased) back through the channel.
fn fake_http(responses: Vec<&'static str>) -> (String, std_mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std_mpsc::channel();
    std::thread::spawn(move || {
        for resp in responses {
            let (mut s, _) = listener.accept().unwrap();
            let mut head = Vec::new();
            let mut buf = [0u8; 1024];
            // The head may arrive together with a request body.
            while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                let n = s.read(&mut buf).unwrap();
                if n == 0 {
                    break;
                }
                head.extend_from_slice(&buf[..n]);
            }
            // Read the body too: closing with unread data resets the
            // connection before the client sees the response.
            let text = String::from_utf8_lossy(&head).to_lowercase();
            let end = text.find("\r\n\r\n").map_or(head.len(), |i| i + 4);
            let len: usize = text
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .and_then(|v| v.trim().parse().ok())
                .unwrap_or(0);
            while head.len() < end + len {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => head.extend_from_slice(&buf[..n]),
                }
            }
            let _ = tx.send(text);
            s.write_all(resp.as_bytes()).unwrap();
        }
    });
    (format!("http://127.0.0.1:{port}"), rx)
}

struct Client {
    updates: std_mpsc::Receiver<UiUpdate>,
    commands: mpsc::Sender<UiCommand>,
    store: Arc<Mutex<Store>>,
    stop: StopHandle,
    thread: JoinHandle<()>,
}

fn start(gateway_url: String, api_base: String) -> Client {
    let (tx, updates) = std_mpsc::channel();
    let (commands, rx) = mpsc::channel(COMMAND_CAPACITY);
    let config = NetConfig {
        gateway_url,
        api_base,
        delete_token_on_logout: false,
        save_token_on_ready: false,
        cdn_base: None,
        web_identity: false,
    };
    let net = spawn_with(
        config,
        Token::new(TOKEN),
        move |u| {
            let _ = tx.send(u);
        },
        rx,
    );
    Client {
        updates,
        commands,
        store: net.store,
        stop: net.stop,
        thread: net.join,
    }
}

impl Client {
    /// Next update that is not an `Error` (connection errors are expected
    /// when no gateway is running).
    fn next(&self) -> UiUpdate {
        loop {
            match self.updates.recv_timeout(WAIT).expect("no update in time") {
                UiUpdate::Error(_) => continue,
                u => return u,
            }
        }
    }
}

/// Unreachable gateway: the loop keeps retrying in the background.
const NO_GATEWAY: &str = "ws://127.0.0.1:1/";

#[test]
fn ready_fills_store() {
    let (url, server) = fake_gateway(Script::Ready);
    let c = start(url, "http://127.0.0.1:1".into());
    assert_eq!(c.next(), UiUpdate::Ready);
    {
        let s = c.store.lock().unwrap();
        let names: Vec<&str> = s.guilds().iter().map(|g| g.name.as_str()).collect();
        assert_eq!(names, ["Alpha Den", "Beta Hut"]);
        assert_eq!(s.me().username, "cave_tester");
    }
    c.commands.try_send(UiCommand::Shutdown).unwrap();
    c.thread.join().unwrap();
    server.join().unwrap();
}

#[test]
fn close_4004_logs_out_without_retry() {
    let (url, server) = fake_gateway(Script::Close4004);
    let c = start(url, "http://127.0.0.1:1".into());
    assert_eq!(
        c.next(),
        UiUpdate::LoggedOut {
            requested: false,
            token_deleted: true
        }
    );
    // The thread stops by itself: no reconnect, no command needed, and
    // says so last (final review I3).
    c.thread.join().unwrap();
    server.join().unwrap();
    assert_eq!(c.updates.try_recv(), Ok(UiUpdate::NetStopped));
    assert!(c.updates.try_recv().is_err());
}

#[test]
fn rest_401_logs_out() {
    let (api, heads) = fake_http(vec![
        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands
        .try_send(UiCommand::OpenChannel { channel: 5 })
        .unwrap();
    assert_eq!(
        c.next(),
        UiUpdate::LoggedOut {
            requested: false,
            token_deleted: true
        }
    );
    c.thread.join().unwrap();
    let head = heads.recv_timeout(WAIT).unwrap();
    assert!(
        head.starts_with("get /channels/5/messages?limit=50 "),
        "{}",
        head.lines().next().unwrap_or("")
    );
    assert!(head.contains(&format!("authorization: {TOKEN}")));
    assert!(head.contains("x-super-properties: "));
}

#[test]
fn rest_429_retries_once_then_loads_history() {
    let (api, heads) = fake_http(vec![
        "HTTP/1.1 429 Too Many Requests\r\nContent-Type: application/json\r\nContent-Length: 35\r\nConnection: close\r\n\r\n{\"retry_after\":0.05,\"global\":false}",
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n[]",
    ]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands
        .try_send(UiCommand::OpenChannel { channel: 7 })
        .unwrap();
    assert_eq!(c.next(), UiUpdate::Messages(7));
    assert_eq!(
        heads.recv_timeout(WAIT).unwrap(),
        heads.recv_timeout(WAIT).unwrap()
    );
    c.commands.try_send(UiCommand::Shutdown).unwrap();
    c.thread.join().unwrap();
}

#[test]
fn invalid_message_reports_spanish_error() {
    let c = start(NO_GATEWAY.into(), "http://127.0.0.1:1".into());
    c.commands
        .try_send(UiCommand::Send {
            channel: 1,
            content: "   ".into(),
            reply_to: None,
            seq: 1,
        })
        .unwrap();
    let err = loop {
        match c.updates.recv_timeout(WAIT).unwrap() {
            UiUpdate::Error(e) if e.starts_with("No se pudo enviar") => break e,
            _ => continue,
        }
    };
    assert_eq!(err, "No se pudo enviar el mensaje: el mensaje está vacío.");
    assert!(!err.contains(TOKEN));
    c.commands.try_send(UiCommand::Shutdown).unwrap();
    c.thread.join().unwrap();
}

/// HTTP server that accepts connections and never answers.
fn hanging_http() -> String {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        let mut held = Vec::new();
        for s in listener.incoming().flatten() {
            held.push(s);
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn joins_within(thread: JoinHandle<()>, limit: Duration) -> bool {
    let start = std::time::Instant::now();
    while !thread.is_finished() {
        if start.elapsed() > limit {
            return false;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    thread.join().is_ok()
}

#[test]
fn stop_works_with_full_queue_and_hanging_rest() {
    let c = start(NO_GATEWAY.into(), hanging_http());
    c.commands
        .try_send(UiCommand::OpenChannel { channel: 5 })
        .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    while c.commands.try_send(UiCommand::Typing(5)).is_ok() {}
    // Queue full: a queued Shutdown would be dropped.
    assert!(c.commands.try_send(UiCommand::Shutdown).is_err());
    c.stop.shutdown();
    assert!(joins_within(c.thread, Duration::from_secs(1)));
    let updates: Vec<_> = c.updates.try_iter().collect();
    assert!(
        !updates
            .iter()
            .any(|u| matches!(u, UiUpdate::LoggedOut { .. }))
    );
    // Whatever ends the worker, the UI hears it last (final review I3).
    assert_eq!(updates.last(), Some(&UiUpdate::NetStopped));
}

#[test]
fn stop_logout_emits_logged_out() {
    let c = start(NO_GATEWAY.into(), hanging_http());
    c.commands
        .try_send(UiCommand::OpenChannel { channel: 5 })
        .unwrap();
    c.stop.logout();
    c.stop.shutdown(); // ignored: the first request wins
    assert_eq!(
        c.next(),
        UiUpdate::LoggedOut {
            requested: true,
            token_deleted: true
        }
    );
    assert!(joins_within(c.thread, Duration::from_secs(1)));
}

#[test]
fn open_403_reports_channel_denied_without_error() {
    let (api, _heads) = fake_http(vec![
        "HTTP/1.1 403 Forbidden\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
    ]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands
        .try_send(UiCommand::OpenChannel { channel: 5 })
        .unwrap();
    assert_eq!(c.next(), UiUpdate::ChannelDenied(5));
    c.stop.shutdown();
    c.thread.join().unwrap();
    assert!(
        !c.updates
            .try_iter()
            .any(|u| matches!(u, UiUpdate::Error(e) if e.contains("abrir")))
    );
}

#[test]
fn send_reports_seq_and_message_id() {
    let (api, _heads) = fake_http(vec![
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"id\":\"77\"}",
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |seq| UiCommand::Send {
        channel: 5,
        content: "hola".into(),
        reply_to: None,
        seq,
    };
    c.commands.try_send(send(1)).unwrap();
    c.commands.try_send(send(2)).unwrap();
    assert_eq!(
        c.next(),
        UiUpdate::Sent {
            seq: 1,
            message: Some(77)
        }
    );
    assert_eq!(c.next(), UiUpdate::SendFailed { seq: 2 });
    c.stop.shutdown();
    c.thread.join().unwrap();
}

/// Fake gateway that sends READY and then hands every text frame the
/// client sends to the returned channel.
fn recording_gateway() -> (String, std_mpsc::Receiver<String>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = std_mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async move {
            let listener = tokio::net::TcpListener::from_std(listener).unwrap();
            let (tcp, _) = listener.accept().await.unwrap();
            let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let mut z = Compress::new(Compression::default(), true);
            ws.send(Message::binary(deflate(&mut z, HELLO)))
                .await
                .unwrap();
            while let Some(Ok(m)) = ws.next().await {
                if let Message::Text(t) = m {
                    let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                    if v["op"] == 2 {
                        let frame = format!(r#"{{"op":0,"s":1,"t":"READY","d":{READY}}}"#);
                        ws.send(Message::binary(deflate(&mut z, frame.as_bytes())))
                            .await
                            .unwrap();
                    } else if tx.send(t.to_string()).is_err() {
                        break;
                    }
                }
            }
        });
    });
    (format!("ws://127.0.0.1:{port}{GATEWAY_QUERY}"), rx)
}

/// Next gateway frame with `channels` in an op 37 (the bulk op 37 after
/// READY has none).
fn next_channels_op(frames: &std_mpsc::Receiver<String>) -> serde_json::Value {
    loop {
        let t = frames.recv_timeout(WAIT).expect("no op 37 with channels");
        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
        if v["op"] == 37
            && v["d"]["subscriptions"]
                .as_object()
                .is_some_and(|m| m.values().any(|g| g.get("channels").is_some()))
        {
            break v;
        }
    }
}

#[test]
fn member_list_subscribes_and_unsubscribes() {
    let (gw, frames) = recording_gateway();
    let c = start(gw, "http://127.0.0.1:9".into());
    assert_eq!(c.next(), UiUpdate::Ready);
    let watch = |index| UiCommand::WatchMembers {
        guild: 9,
        channel: 5,
        index,
    };
    c.commands.try_send(watch(0)).unwrap();
    assert_eq!(c.next(), UiUpdate::MemberList);
    let v = next_channels_op(&frames);
    assert_eq!(
        v["d"]["subscriptions"]["9"]["channels"]["5"],
        serde_json::json!([[0, 99]])
    );
    assert_eq!(v["d"]["subscriptions"]["9"]["typing"], true);
    // Same ranges: nothing new. Further down: the next range.
    c.commands.try_send(watch(10)).unwrap();
    c.commands.try_send(watch(160)).unwrap();
    let v = next_channels_op(&frames);
    assert_eq!(
        v["d"]["subscriptions"]["9"]["channels"]["5"],
        serde_json::json!([[0, 99], [100, 199], [200, 299]])
    );
    assert!(c.store.lock().unwrap().member_list().is_some());
    c.commands.try_send(UiCommand::UnwatchMembers).unwrap();
    assert_eq!(c.next(), UiUpdate::MemberList);
    let v = next_channels_op(&frames);
    assert_eq!(
        v["d"]["subscriptions"]["9"]["channels"],
        serde_json::json!({})
    );
    assert!(c.store.lock().unwrap().member_list().is_none());
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn timed_presence_expires_locally_without_settings_requests() {
    use dl_core::presence::{CustomStatus, Status};
    let (gw, _frames) = recording_gateway();
    let (api, _heads) = fake_http(Vec::new());
    let c = start(gw, api);
    assert_eq!(c.next(), UiUpdate::Ready);
    let owner = c.store.lock().unwrap().me().id;
    c.commands
        .try_send(UiCommand::SetPresence {
            status: Status::Idle,
            custom: Some(CustomStatus {
                text: "Temporal".into(),
                expires_at_ms: Some(2),
                ..Default::default()
            }),
        })
        .unwrap();
    assert_eq!(c.next(), UiUpdate::Me);
    for deadline in [1, 2] {
        c.commands
            .try_send(UiCommand::ExpirePresence { owner, deadline })
            .unwrap();
    }
    assert_eq!(c.next(), UiUpdate::Me);
    assert!(c.store.lock().unwrap().my_custom_status().is_none());
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn set_presence_sends_op3_and_saves_settings() {
    use dl_core::presence::{CustomStatus, Status};
    let (gw, frames) = recording_gateway();
    let ok = r#"{"settings":"WgA="}"#;
    let resp: &'static str = Box::leak(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{ok}",
            ok.len()
        )
        .into_boxed_str(),
    );
    let (api, heads) = fake_http(vec![resp, resp]);
    let c = start(gw, api);
    assert_eq!(c.next(), UiUpdate::Ready);
    let custom = CustomStatus {
        text: "Probando".into(),
        emoji: "🧪".into(),
        ..Default::default()
    };
    c.commands
        .try_send(UiCommand::SetPresence {
            status: Status::Dnd,
            custom: Some(custom.clone()),
        })
        .unwrap();
    assert_eq!(c.next(), UiUpdate::Me);
    assert_eq!(c.store.lock().unwrap().my_status(), "dnd");
    assert_eq!(c.store.lock().unwrap().my_custom_status(), Some(&custom));
    // op 3 on the gateway (op 37 and the like may come first).
    let op3 = loop {
        let t = frames.recv_timeout(WAIT).expect("no op 3");
        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
        if v["op"] == 3 {
            break v;
        }
    };
    assert_eq!(op3["d"]["status"], "dnd");
    assert_eq!(op3["d"]["activities"][0]["type"], 4);
    assert_eq!(op3["d"]["activities"][0]["state"], "Probando");
    // Then the settings proto: read, then written back.
    let get = heads.recv_timeout(WAIT).unwrap();
    assert!(get.starts_with("get /users/@me/settings-proto/1 "), "{get}");
    let patch = heads.recv_timeout(WAIT).unwrap();
    assert!(
        patch.starts_with("patch /users/@me/settings-proto/1 "),
        "{patch}"
    );
    assert!(patch.contains("\"settings\":\""));
    assert!(patch.contains(&format!("authorization: {TOKEN}")));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn profile_save_shows_discord_reason_without_toast() {
    use dl_core::profile::{ImageChange, ProfileFields, ProfileSave};
    let refusal = concat!(
        r#"{"message":"Cuerpo de formulario no válido","code":50035,"errors":{"banner":"#,
        r#"{"_errors":[{"code":"BANNER_PREMIUM_REQUIRED","message":"Necesitas Nitro."}]}}}"#
    );
    let resp: &'static str = Box::leak(
        format!(
            "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{refusal}",
            refusal.len()
        )
        .into_boxed_str(),
    );
    let (api, heads) = fake_http(vec![resp]);
    let c = start(NO_GATEWAY.into(), api);
    let save = ProfileSave {
        old: ProfileFields::default(),
        new: ProfileFields {
            global_name: "Nuevo".into(),
            ..Default::default()
        },
        avatar: ImageChange::Keep,
        banner: ImageChange::Set("data:image/jpeg;base64,AAAA".into()),
    };
    c.commands
        .try_send(UiCommand::SaveProfile(Box::new(save)))
        .unwrap();
    let text = match c.next() {
        UiUpdate::ProfileFailed(t) => t,
        other => panic!("{other:?}"),
    };
    assert_eq!(
        text,
        // Discord already says «Nitro»: no extra hint.
        "No se pudo guardar el perfil: Banner: Necesitas Nitro."
    );
    let head = heads.recv_timeout(WAIT).unwrap();
    assert!(head.starts_with("patch /users/@me "), "{head}");
    assert!(head.contains("\"global_name\":\"nuevo\""));
    c.stop.shutdown();
    c.thread.join().unwrap();
    // Never a toast for the editor's errors.
    assert!(
        !c.updates
            .try_iter()
            .any(|u| matches!(u, UiUpdate::Error(e) if e.contains("perfil")))
    );
}

#[test]
fn profile_load_reads_shape() {
    let body = r#"{"user":{"id":"1","username":"cave_tester","global_name":"Cueva","avatar":null},"user_profile":{"bio":"hola","pronouns":"ella","theme_colors":[1,2]},"premium_type":2}"#;
    let resp: &'static str = Box::leak(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_boxed_str(),
    );
    let (api, heads) = fake_http(vec![resp]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands.try_send(UiCommand::LoadProfile).unwrap();
    match c.next() {
        UiUpdate::Profile(p) => {
            assert_eq!(p.fields.bio, "hola");
            assert_eq!(p.fields.theme_colors, Some([1, 2]));
            assert!(p.nitro);
        }
        other => panic!("{other:?}"),
    }
    let head = heads.recv_timeout(WAIT).unwrap();
    // No READY yet: our id is 0, still a well-formed path.
    assert!(head.starts_with("get /users/0/profile?"), "{head}");
    c.stop.shutdown();
    c.thread.join().unwrap();
}

/// Respuesta HTTP fija para `fake_http`.
fn http(status: &str, body: &str) -> &'static str {
    Box::leak(
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_boxed_str(),
    )
}

/// La ficha de alguien: si en el servidor ya no está, su perfil global; la
/// nota aparte; y si Discord no lo da, el motivo.
#[test]
fn user_card_falls_back_and_explains() {
    let (api, heads) = fake_http(vec![
        http("404 Not Found", "{}"),
        http(
            "200 OK",
            r#"{"user":{"id":"7","username":"ana"},"user_profile":{"bio":"hola"}}"#,
        ),
        http("404 Not Found", "{}"),
        http("403 Forbidden", "{}"),
        http("200 OK", r#"{"note":"amiga"}"#),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let ask = |guild| {
        c.commands
            .try_send(UiCommand::LoadUserCard { user: 7, guild })
            .unwrap();
    };
    ask(Some(9));
    match c.next() {
        UiUpdate::UserCard {
            user: 7,
            guild: Some(9),
            result: Ok(p),
        } => assert_eq!(p.bio, "hola"),
        other => panic!("{other:?}"),
    }
    match c.next() {
        UiUpdate::UserNote { user: 7, note } => assert_eq!(note, ""),
        other => panic!("{other:?}"),
    }
    let head = heads.recv_timeout(WAIT).unwrap();
    assert!(head.contains("guild_id=9"), "{head}");
    let head = heads.recv_timeout(WAIT).unwrap();
    assert!(!head.contains("guild_id"), "{head}");
    ask(None);
    match c.next() {
        UiUpdate::UserCard { result: Err(t), .. } => {
            assert!(t.starts_with("Discord no enseña"), "{t}")
        }
        other => panic!("{other:?}"),
    }
    match c.next() {
        UiUpdate::UserNote { note, .. } => assert_eq!(note, "amiga"),
        other => panic!("{other:?}"),
    }
    c.stop.shutdown();
    c.thread.join().unwrap();
}

/// Siguiente respuesta de servidores (salta los cambios del Store).
fn server_reply(c: &Client) -> crate::bridge::ServerReply {
    loop {
        if let UiUpdate::Server(r) = c.next() {
            return r;
        }
    }
}

#[test]
fn create_guild_applies_the_answer_and_reports_its_id() {
    use crate::bridge::{ServerOp, ServerReply};
    let (api, heads) = fake_http(vec![http(
        "201 Created",
        r#"{"id":"77","name":"Casa nueva","owner_id":"0","roles":[{"id":"77","permissions":"0"}],"channels":[{"id":"78","type":0,"name":"general","position":0}]}"#,
    )]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands
        .try_send(UiCommand::Server(ServerOp::Create {
            name: "Casa nueva".into(),
            icon: Some("data:image/png;base64,AAAA".into()),
        }))
        .unwrap();
    // El Store cambia antes de la respuesta (sin esperar al gateway).
    assert_eq!(c.next(), UiUpdate::Guilds);
    assert_eq!(server_reply(&c), ServerReply::Created(77));
    {
        let s = c.store.lock().unwrap();
        let g = s.guilds().iter().find(|g| g.id == 77).unwrap();
        assert_eq!(g.name, "Casa nueva");
        assert_eq!(g.channels.len(), 1);
    }
    let head = heads.recv_timeout(WAIT).unwrap();
    assert!(head.starts_with("post /guilds "), "{head}");
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn invites_preview_join_and_captcha() {
    use crate::bridge::{ServerOp, ServerReply};
    let (api, heads) = fake_http(vec![
        http(
            "200 OK",
            r#"{"code":"abc","guild":{"id":"5","name":"Rust ES","icon":null},"approximate_member_count":10,"approximate_presence_count":3}"#,
        ),
        http(
            "400 Bad Request",
            r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"x","captcha_service":"hcaptcha"}"#,
        ),
        http(
            "404 Not Found",
            r#"{"message":"Unknown Invite","code":10006}"#,
        ),
        http(
            "200 OK",
            r#"{"code":"abc","guild_id":"5","new_member":true}"#,
        ),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |op| c.commands.try_send(UiCommand::Server(op)).unwrap();
    send(ServerOp::Preview("abc".into()));
    match server_reply(&c) {
        ServerReply::Preview(Some(p)) => {
            assert_eq!((p.guild_id, p.name.as_str()), (Some(5), "Rust ES"));
            assert_eq!((p.members, p.online), (Some(10), Some(3)));
        }
        other => panic!("{other:?}"),
    }
    send(ServerOp::Join("abc".into()));
    // Nunca se intenta resolver: la interfaz manda al navegador.
    assert_eq!(server_reply(&c), ServerReply::Captcha("abc".into()));
    send(ServerOp::Preview("gone".into()));
    assert_eq!(server_reply(&c), ServerReply::Preview(None));
    send(ServerOp::Join("abc".into()));
    assert_eq!(server_reply(&c), ServerReply::Joined(Some(5)));
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(
        heads[0].starts_with("get /invites/abc?with_counts=true"),
        "{}",
        heads[0]
    );
    assert!(heads[1].starts_with("post /invites/abc "), "{}", heads[1]);
    assert!(heads[2].starts_with("get /invites/gone?"), "{}", heads[2]);
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn invite_cards_answer_with_their_link() {
    use crate::bridge::{ServerOp, ServerReply};
    use dl_core::invite_card::InviteLink;
    let (api, heads) = fake_http(vec![
        http(
            "200 OK",
            r#"{"code":"abc","guild":{"id":"5","name":"Rust ES"}}"#,
        ),
        http(
            "404 Not Found",
            r#"{"message":"Unknown Invite","code":10006}"#,
        ),
        http("403 Forbidden", "{}"),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let ask = |code: &str, event: Option<u64>| {
        let link = InviteLink {
            code: code.into(),
            event,
        };
        let op = ServerOp::Card(link.clone());
        c.commands.try_send(UiCommand::Server(op)).unwrap();
        match server_reply(&c) {
            ServerReply::Card { link: l, card } => {
                assert_eq!(l, link);
                card
            }
            other => panic!("{other:?}"),
        }
    };
    let card = ask("abc", Some(7)).unwrap().unwrap();
    assert_eq!((card.id, card.name.as_str()), (Some(5), "Rust ES"));
    assert_eq!(ask("gone", None), Ok(None));
    assert_eq!(ask("no", None), Err(()));
    let head = heads.recv_timeout(WAIT).unwrap();
    assert!(
        head.starts_with("get /invites/abc?") && head.contains("guild_scheduled_event_id=7"),
        "{head}"
    );
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn channel_invite_and_leave_requests() {
    use crate::bridge::{ServerOp, ServerReply};
    use dl_core::guild_ops::{IconChange, NewChannel};
    let (api, heads) = fake_http(vec![
        http(
            "403 Forbidden",
            r#"{"message":"Missing Permissions","code":50013}"#,
        ),
        http("200 OK", r#"{"code":"Zx9-a"}"#),
        http("200 OK", r#"{"id":"5","name":"Otro nombre"}"#),
        http("204 No Content", ""),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |op| c.commands.try_send(UiCommand::Server(op)).unwrap();
    send(ServerOp::Channel {
        guild: 5,
        name: "nuevo".into(),
        kind: NewChannel::Voice,
        parent: Some(6),
    });
    match server_reply(&c) {
        ServerReply::Failed(text) => {
            assert_eq!(
                text,
                "No se pudo crear el canal: no tienes permiso para hacerlo en este servidor."
            );
        }
        other => panic!("{other:?}"),
    }
    send(ServerOp::Invite(9));
    assert_eq!(
        server_reply(&c),
        ServerReply::InviteLink("https://discord.gg/Zx9-a".into())
    );
    send(ServerOp::Edit {
        guild: 5,
        name: Some("Otro nombre".into()),
        icon: IconChange::Keep,
    });
    assert_eq!(server_reply(&c), ServerReply::Edited(5));
    send(ServerOp::Leave(5));
    assert_eq!(server_reply(&c), ServerReply::Left(5));
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(
        heads[0].starts_with("post /guilds/5/channels "),
        "{}",
        heads[0]
    );
    assert!(
        heads[1].starts_with("post /channels/9/invites "),
        "{}",
        heads[1]
    );
    assert!(heads[2].starts_with("patch /guilds/5 "), "{}", heads[2]);
    assert!(
        heads[3].starts_with("delete /users/@me/guilds/5 "),
        "{}",
        heads[3]
    );
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn an_empty_channel_reports_its_beginning() {
    let (api, _heads) = fake_http(vec![http("200 OK", "[]")]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands
        .try_send(UiCommand::OpenChannel { channel: 5 })
        .unwrap();
    assert_eq!(c.next(), UiUpdate::Messages(5));
    // Sin esto la interfaz se quedaba en «Cargando mensajes…».
    assert_eq!(
        c.next(),
        UiUpdate::OlderLoaded {
            channel: 5,
            start: true
        }
    );
    c.stop.shutdown();
    c.thread.join().unwrap();
}

/// Siguiente respuesta de moderación o roles (salta los cambios del Store).
fn role_reply(c: &Client) -> crate::bridge::RoleReply {
    loop {
        if let UiUpdate::Roles(r) = c.next() {
            return r;
        }
    }
}

#[test]
fn moderation_sends_the_encoded_reason_and_reads_the_member() {
    use crate::bridge::{RoleDone, RoleOp, RoleReply};
    use dl_core::guild_roles::audit_reason;
    let (api, heads) = fake_http(vec![
        http(
            "200 OK",
            r#"{"user":{"id":"8","username":"rocky"},"roles":["4"],"communication_disabled_until":null}"#,
        ),
        http("204 No Content", ""),
        http("204 No Content", ""),
        http(
            "403 Forbidden",
            r#"{"message":"Missing Permissions","code":50013}"#,
        ),
        http(
            "404 Not Found",
            r#"{"message":"Unknown Member","code":10007}"#,
        ),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |op| c.commands.try_send(UiCommand::Roles(op)).unwrap();
    let (guild, user) = (5, 8);
    send(RoleOp::Member { guild, user });
    match role_reply(&c) {
        RoleReply::Member {
            user: 8,
            info: Some(info),
            ..
        } => assert_eq!((&info.roles[..], info.timeout_ms), (&[4][..], None)),
        other => panic!("{other:?}"),
    }
    send(RoleOp::Ban {
        guild,
        user,
        delete_seconds: 3600,
        reason: audit_reason("Spam ñ\r\nAuthorization: x"),
    });
    assert_eq!(role_reply(&c), RoleReply::Done(RoleDone::Banned));
    send(RoleOp::Kick {
        guild,
        user,
        reason: None,
    });
    assert_eq!(role_reply(&c), RoleReply::Done(RoleDone::Kicked));
    send(RoleOp::Timeout {
        guild,
        user,
        until_ms: Some(1_766_000_000_000),
        reason: None,
    });
    assert_eq!(
        role_reply(&c),
        RoleReply::Failed(
            "No se pudo aislar: no tienes permiso para hacerlo en este servidor.".into()
        )
    );
    send(RoleOp::Member { guild, user });
    assert_eq!(
        role_reply(&c),
        RoleReply::Member {
            guild,
            user,
            info: None
        }
    );
    let heads: Vec<String> = (0..5).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(
        heads[0].starts_with("get /guilds/5/members/8 "),
        "{}",
        heads[0]
    );
    assert!(
        heads[1].starts_with("put /guilds/5/bans/8 "),
        "{}",
        heads[1]
    );
    // Una sola cabecera, codificada (el texto llega en minúsculas aquí).
    assert!(
        heads[1].contains("x-audit-log-reason: spam%20%c3%b1%20%20authorization%3a%20x\r\n"),
        "{}",
        heads[1]
    );
    assert!(
        heads[2].starts_with("delete /guilds/5/members/8 "),
        "{}",
        heads[2]
    );
    assert!(!heads[2].contains("x-audit-log-reason"));
    assert!(
        heads[3].starts_with("patch /guilds/5/members/8 "),
        "{}",
        heads[3]
    );
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn role_changes_reach_the_store_before_the_answer() {
    use crate::bridge::{RoleDone, RoleOp, RoleReply, ServerOp};
    let (api, heads) = fake_http(vec![
        http(
            "201 Created",
            r#"{"id":"77","name":"Casa","owner_id":"0","roles":[{"id":"77","permissions":"0"}],"channels":[]}"#,
        ),
        http(
            "200 OK",
            r#"{"id":"80","name":"Nuevo rol","permissions":"0","position":1,"color":0}"#,
        ),
        http(
            "200 OK",
            r#"[{"id":"77","permissions":"0","position":0},{"id":"80","name":"Nuevo rol","permissions":"0","position":2}]"#,
        ),
        http("204 No Content", ""),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    c.commands
        .try_send(UiCommand::Server(ServerOp::Create {
            name: "Casa".into(),
            icon: None,
        }))
        .unwrap();
    let _ = server_reply(&c);
    let send = |op| c.commands.try_send(UiCommand::Roles(op)).unwrap();
    let position = || {
        let s = c.store.lock().unwrap();
        s.role_meta(77, 80).map(|m| m.position)
    };
    send(RoleOp::Create {
        guild: 77,
        name: "Nuevo rol".into(),
    });
    assert_eq!(
        role_reply(&c),
        RoleReply::Done(RoleDone::Created {
            guild: 77,
            role: 80
        })
    );
    assert_eq!(position(), Some(1));
    send(RoleOp::Move {
        guild: 77,
        positions: vec![(80, 2)],
    });
    assert_eq!(role_reply(&c), RoleReply::Done(RoleDone::Moved(77)));
    assert_eq!(position(), Some(2));
    send(RoleOp::Delete {
        guild: 77,
        role: 80,
    });
    assert_eq!(
        role_reply(&c),
        RoleReply::Done(RoleDone::Deleted {
            guild: 77,
            role: 80
        })
    );
    assert_eq!(position(), None);
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(
        heads[1].starts_with("post /guilds/77/roles "),
        "{}",
        heads[1]
    );
    assert!(
        heads[2].starts_with("patch /guilds/77/roles "),
        "{}",
        heads[2]
    );
    assert!(
        heads[3].starts_with("delete /guilds/77/roles/80 "),
        "{}",
        heads[3]
    );
    c.stop.shutdown();
    c.thread.join().unwrap();
}

use crate::bridge::{AdminOp, AdminReply};

fn admin(c: &Client, seq: u64, op: AdminOp) -> Result<AdminReply, String> {
    use crate::bridge::{ServerOp, ServerReply};
    let op = ServerOp::Admin {
        seq,
        guild: 5,
        op: Box::new(op),
    };
    c.commands.try_send(UiCommand::Server(op)).unwrap();
    match server_reply(c) {
        ServerReply::Admin { seq: s, result } => {
            assert_eq!(s, seq);
            result
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn admin_errors_say_why_and_never_close_the_session() {
    let (api, heads) = fake_http(vec![
        http(
            "403 Forbidden",
            r#"{"message":"Missing Permissions","code":50013}"#,
        ),
        // Acción sensible sin 2FA: es un 401, pero la sesión es válida.
        http(
            "401 Unauthorized",
            r#"{"message":"Two factor is required","code":60003}"#,
        ),
        http("204 No Content", ""),
        http("200 OK", "no es json"),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let denied = admin(&c, 1, AdminOp::Bans(None)).unwrap_err();
    assert!(
        denied.starts_with("No se pudieron leer los baneos: no tienes permiso"),
        "{denied}"
    );
    let two = admin(&c, 2, AdminOp::Unban(9)).unwrap_err();
    assert!(
        two.starts_with("No se pudo desbanear") && two.contains("dos pasos"),
        "{two}"
    );
    // Y se puede seguir.
    assert_eq!(admin(&c, 3, AdminOp::Unban(9)), Ok(AdminReply::Done));
    assert!(admin(&c, 4, AdminOp::Rules).is_err());
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(heads[0].starts_with("get /guilds/5/bans?limit=50 "));
    assert!(heads[2].starts_with("delete /guilds/5/bans/9 "));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn server_profile_saves_both_parts_and_tells_a_partial_save() {
    use dl_core::guild_profile::{GuildProfileSave, parse, save};
    const PROFILE: &str = r#"{"user":{"id":"1","username":"yo"},"premium_type":2,
        "guild_member":{"nick":"Jefa","avatar":null},"guild_member_profile":{"pronouns":""}}"#;
    let (api, heads) = fake_http(vec![
        http("200 OK", r#"{"user":{"id":"1"},"roles":[],"nick":"Jefa"}"#),
        http(
            "400 Bad Request",
            r#"{"message":"Invalid Form Body","code":50035}"#,
        ),
        http("200 OK", r#"{"user":{"id":"1"},"roles":[],"nick":"Jefa"}"#),
        http("200 OK", "{}"),
        http("200 OK", PROFILE),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let old = parse(br#"{"user":{"id":"1","username":"yo"}}"#).unwrap();
    let new = GuildProfileSave {
        nick: "Jefa".into(),
        pronouns: "ella".into(),
        ..Default::default()
    };
    let (member, profile) = save(5, &old, &new, false).unwrap();
    let op = || AdminOp::SaveProfile {
        member: member.clone(),
        profile: profile.clone(),
    };
    let half = admin(&c, 1, op()).unwrap_err();
    assert!(
        half.starts_with("El apodo y el avatar se guardaron; lo demás no."),
        "{half}"
    );
    match admin(&c, 2, op()) {
        Ok(AdminReply::Profile(p)) => assert_eq!(p.nick, "Jefa"),
        other => panic!("{other:?}"),
    }
    let heads: Vec<String> = (0..5).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(heads[0].starts_with("patch /guilds/5/members/@me "));
    assert!(heads[1].starts_with("patch /guilds/5/profile/@me "));
    assert!(heads[4].starts_with("get /users/") && heads[4].contains("guild_id=5"));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

/// Siguiente respuesta social (salta los cambios del Store).
fn social_reply(c: &Client) -> crate::bridge::SocialReply {
    use crate::bridge::SocialReply;
    loop {
        match c.next() {
            UiUpdate::Social(SocialReply::Changed) => {}
            UiUpdate::Social(r) => return r,
            _ => {}
        }
    }
}

#[test]
fn friends_are_applied_and_a_captcha_is_only_reported() {
    use crate::bridge::{SocialOp, SocialReply};
    let (api, heads) = fake_http(vec![
        http(
            "400 Bad Request",
            r#"{"captcha_key":["captcha-required"],"captcha_sitekey":"x"}"#,
        ),
        http(
            "400 Bad Request",
            r#"{"message":"No users with DiscordTag exist","code":80004}"#,
        ),
        http("204 No Content", ""),
        http("204 No Content", ""),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |op| c.commands.try_send(UiCommand::Social(op)).unwrap();
    let add = |name: &str| SocialOp::AddFriend {
        name: name.into(),
        tag: None,
    };
    send(add("ana"));
    assert_eq!(social_reply(&c), SocialReply::Captcha);
    send(add("nadie"));
    let SocialReply::Failed(why) = social_reply(&c) else {
        panic!("se esperaba un fallo")
    };
    assert!(why.contains("no existe nadie"), "{why}");
    // Con los datos de la persona en el Store no se espera al evento.
    let known = r#"{"id":"77","type":1,"user":{"id":"77","username":"ana"}}"#;
    let known = serde_json::value::RawValue::from_string(known.into()).unwrap();
    c.store
        .lock()
        .unwrap()
        .apply_dispatch("RELATIONSHIP_ADD", &known)
        .unwrap();
    send(SocialOp::Block(77));
    assert_eq!(social_reply(&c), SocialReply::Done);
    assert!(c.store.lock().unwrap().is_blocked(77));
    send(SocialOp::Remove(77));
    assert_eq!(social_reply(&c), SocialReply::Done);
    assert!(!c.store.lock().unwrap().is_blocked(77));
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    // Tras el captcha no se reintenta la misma solicitud.
    assert!(heads[0].starts_with("post /users/@me/relationships "));
    assert!(heads[1].starts_with("post /users/@me/relationships "));
    assert!(heads[2].starts_with("put /users/@me/relationships/77 "));
    assert!(heads[3].starts_with("delete /users/@me/relationships/77 "));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn a_group_is_created_edited_and_left() {
    use crate::bridge::{SocialOp, SocialReply};
    use dl_core::guild_ops::IconChange;
    const GROUP: &str = r#"{"id":"90","type":3,"name":null,"owner_id":"1","recipients":[{"id":"2","username":"ana"},{"id":"3","username":"rocky"}]}"#;
    const NAMED: &str = r#"{"id":"90","type":3,"name":"Cena","owner_id":"1","recipients":[{"id":"2","username":"ana"},{"id":"3","username":"rocky"}]}"#;
    let (api, heads) = fake_http(vec![
        http("200 OK", GROUP),
        http("200 OK", NAMED),
        http("204 No Content", ""),
        http("200 OK", NAMED),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |op| c.commands.try_send(UiCommand::Social(op)).unwrap();
    send(SocialOp::CreateGroup(vec![2, 3]));
    assert_eq!(social_reply(&c), SocialReply::GroupCreated(90));
    send(SocialOp::EditGroup {
        channel: 90,
        name: Some("Cena".into()),
        icon: IconChange::Keep,
    });
    assert_eq!(social_reply(&c), SocialReply::Done);
    let people = |c: &Client| {
        c.store
            .lock()
            .unwrap()
            .dm(90)
            .map(|ch| ch.recipients().len())
    };
    assert_eq!(
        c.store.lock().unwrap().dm(90).map(|ch| ch.name.to_string()),
        Some("Cena".into())
    );
    assert_eq!(people(&c), Some(2));
    send(SocialOp::RemovePerson {
        channel: 90,
        user: 3,
    });
    assert_eq!(social_reply(&c), SocialReply::Done);
    assert_eq!(people(&c), Some(1));
    send(SocialOp::Leave {
        channel: 90,
        silent: true,
    });
    assert_eq!(social_reply(&c), SocialReply::Left(90));
    assert_eq!(people(&c), None);
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(heads[2].starts_with("delete /channels/90/recipients/3 "));
    assert!(heads[3].starts_with("delete /channels/90?silent=true "));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn the_inbox_is_paged_and_a_mention_can_be_dropped() {
    use crate::bridge::{SocialOp, SocialReply};
    let (api, heads) = fake_http(vec![
        http(
            "200 OK",
            r#"[{"id":"30","channel_id":"5","content":"hola","author":{"id":"2","username":"ana"}}]"#,
        ),
        http("204 No Content", ""),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    let send = |op| c.commands.try_send(UiCommand::Social(op)).unwrap();
    send(SocialOp::Mentions {
        seq: 4,
        filter: Default::default(),
        before: None,
    });
    let SocialReply::Mentions { seq: 4, page } = social_reply(&c) else {
        panic!("se esperaban menciones")
    };
    let page = page.unwrap();
    assert_eq!((page.messages[0].id, page.next), (30, None));
    send(SocialOp::DropMention(30));
    assert_eq!(social_reply(&c), SocialReply::MentionDropped(30));
    let heads: Vec<String> = (0..2).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(heads[0].starts_with("get /users/@me/mentions?limit=25&roles=true&everyone=true "));
    assert!(heads[1].starts_with("delete /users/@me/mentions/30 "));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

/// Un servidor propio (77) con el canal #general (78).
const HOUSE: &str = r#"{"id":"77","name":"Casa","owner_id":"0","roles":[{"id":"77","permissions":"0"}],
    "channels":[{"id":"78","type":0,"name":"general","last_message_id":"900"}]}"#;

fn own_house(c: &Client) {
    use crate::bridge::ServerOp;
    c.commands
        .try_send(UiCommand::Server(ServerOp::Create {
            name: "Casa".into(),
            icon: None,
        }))
        .unwrap();
    let _ = server_reply(c);
}

fn thread_reply(c: &Client) -> crate::bridge::ThreadReply {
    loop {
        if let UiUpdate::Threads(r) = c.next() {
            return r;
        }
    }
}

#[test]
fn threads_are_listed_created_joined_and_archived() {
    use crate::bridge::{NewThread, ThreadOp, ThreadReply};
    use dl_core::threads::{Answer, NewKind, Query};
    const THREAD: &str = r#"{"id":"90","type":11,"parent_id":"78","name":"Ideas","owner_id":"0",
        "thread_metadata":{"archived":false,"locked":false}}"#;
    let (api, heads) = fake_http(vec![
        http("201 Created", HOUSE),
        http(
            "202 Accepted",
            r#"{"message":"Index not yet available. Try again later","code":110000,"retry_after":2}"#,
        ),
        http(
            "200 OK",
            r#"{"threads":[{"id":"91","type":11,"parent_id":"78","name":"Viejo",
                "thread_metadata":{"archived":true}}],"has_more":false,"total_results":1}"#,
        ),
        http("201 Created", THREAD),
        http(
            "400 Bad Request",
            r#"{"message":"Cannot send","code":50006}"#,
        ),
        http("204 No Content", ""),
        http(
            "200 OK",
            r#"{"id":"90","type":11,"parent_id":"78","name":"Ideas","owner_id":"0",
                "thread_metadata":{"archived":true,"locked":false}}"#,
        ),
        http(
            "403 Forbidden",
            r#"{"message":"Missing Permissions","code":50013}"#,
        ),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    own_house(&c);
    let send = |op| c.commands.try_send(UiCommand::Threads(op)).unwrap();
    let list = |seq| ThreadOp::List {
        seq,
        query: Box::new(Query {
            channel: 78,
            archived: Some(true),
            ..Query::default()
        }),
    };
    // El índice aún no está: quien espera es la interfaz, no esta cola.
    send(list(1));
    assert_eq!(
        thread_reply(&c),
        ThreadReply::List {
            seq: 1,
            result: Ok(Answer::NotReady(2000))
        }
    );
    send(list(2));
    match thread_reply(&c) {
        ThreadReply::List {
            seq: 2,
            result: Ok(Answer::Ready(page)),
        } => assert_eq!(page.cards[0].name, "Viejo"),
        other => panic!("{other:?}"),
    }
    // Lo listado no entra en el Store.
    assert!(c.store.lock().unwrap().thread(91).is_none());

    let new = NewThread {
        channel: 78,
        message: None,
        name: "Ideas".into(),
        kind: NewKind::Public,
        content: "hola".into(),
        tags: Vec::new(),
        post: false,
        after: 1440,
    };
    send(ThreadOp::Create(Box::new(new.clone())));
    assert_eq!(
        thread_reply(&c),
        ThreadReply::Created {
            thread: 90,
            first_failed: true
        }
    );
    let joined = || c.store.lock().unwrap().thread(90).map(|t| t.joined);
    assert_eq!(joined(), Some(true));
    send(ThreadOp::Leave(90));
    assert_eq!(thread_reply(&c), ThreadReply::Done);
    assert_ne!(joined(), Some(true));
    send(ThreadOp::State {
        thread: 90,
        archived: Some(true),
        locked: None,
    });
    assert_eq!(thread_reply(&c), ThreadReply::Done);
    send(ThreadOp::Create(Box::new(new)));
    match thread_reply(&c) {
        ThreadReply::CreateFailed(e) => {
            assert!(e.starts_with("No se pudo crear el hilo"), "{e}");
        }
        other => panic!("{other:?}"),
    }
    let heads: Vec<String> = (0..8).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    for (i, start) in [
        (1, "get /channels/78/threads/search?"),
        (3, "post /channels/78/threads "),
        (4, "post /channels/90/messages "),
        (5, "delete /channels/90/thread-members/@me"),
        (6, "patch /channels/90 "),
    ] {
        assert!(heads[i].starts_with(start), "{}", heads[i]);
    }
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn unread_jump_uses_the_original_mark_and_sorts_the_page() {
    const PAGE: &str = r#"[{"id":"502","channel_id":"78","content":"b","author":{"id":"8","username":"test"},"timestamp":"2026-01-01T00:00:00+00:00"},
        {"id":"501","channel_id":"78","content":"a","author":{"id":"8","username":"test"},"timestamp":"2026-01-01T00:00:00+00:00"}]"#;
    let (api, heads) = fake_http(vec![http("201 Created", HOUSE), http("200 OK", PAGE)]);
    let c = start(NO_GATEWAY.into(), api);
    own_house(&c);
    c.store.lock().unwrap().open_channel(78);
    c.commands
        .try_send(UiCommand::JumpUnread {
            channel: 78,
            after: 500,
        })
        .unwrap();
    loop {
        if let UiUpdate::Jumped {
            channel,
            message,
            found,
        } = c.next()
        {
            assert_eq!((channel, message, found), (78, 501, true));
            break;
        }
    }
    let _ = heads.recv_timeout(WAIT).unwrap();
    assert!(heads.recv_timeout(WAIT).unwrap().contains("after=500"));
    assert!(c.store.lock().unwrap().has_newer(78));
    c.stop.shutdown();
    c.thread.join().unwrap();
}

#[test]
fn search_answers_and_a_far_message_opens_in_its_page() {
    use crate::bridge::{SearchOp, SearchReply};
    use dl_core::search::{Query, Scope};
    use dl_core::threads::Answer;
    const FOUND: &str = r#"{"total_results":1,"messages":[[{"id":"500","channel_id":"78","hit":true,
        "content":"la memoria","author":{"id":"8","username":"ana"},"timestamp":"2026-01-01T00:00:00+00:00"}]]}"#;
    const AROUND: &str = r#"[{"id":"501","channel_id":"78","content":"b","author":{"id":"8","username":"ana"},"timestamp":"2026-01-01T00:00:00+00:00"},
        {"id":"500","channel_id":"78","content":"la memoria","author":{"id":"8","username":"ana"},"timestamp":"2026-01-01T00:00:00+00:00"}]"#;
    let (api, heads) = fake_http(vec![
        http("201 Created", HOUSE),
        http("200 OK", FOUND),
        http("200 OK", AROUND),
        http("200 OK", "[]"),
        http("500 Internal Server Error", "{}"),
        http("500 Internal Server Error", "{}"),
        http("500 Internal Server Error", "{}"),
        http("500 Internal Server Error", "{}"),
    ]);
    let c = start(NO_GATEWAY.into(), api);
    own_house(&c);
    let query = Query {
        scope: Scope::Guild(77),
        text: "memoria".into(),
        filters: Vec::new(),
        oldest_first: false,
        page: 0,
    };
    c.commands
        .try_send(UiCommand::Search(SearchOp::Run {
            seq: 4,
            query: Box::new(query),
        }))
        .unwrap();
    loop {
        match c.next() {
            UiUpdate::Search(SearchReply::Results {
                seq: 4,
                result: Ok(Answer::Ready(r)),
            }) => {
                assert_eq!((r.total, r.hits[0].id, r.hits[0].channel), (1, 500, 78));
                break;
            }
            UiUpdate::Search(other) => panic!("{other:?}"),
            _ => {}
        }
    }
    c.commands
        .try_send(UiCommand::JumpTo {
            channel: 78,
            message: 500,
        })
        .unwrap();
    loop {
        if let UiUpdate::Jumped {
            channel,
            message,
            found,
        } = c.next()
        {
            assert_eq!((channel, message, found), (78, 500, true));
            break;
        }
    }
    let state = || {
        let s = c.store.lock().unwrap();
        let ids: Vec<u64> = s.messages(78).iter().map(|m| m.id).collect();
        (ids, s.has_newer(78))
    };
    // Faltan los recientes (el último conocido es el 900)…
    assert_eq!(state(), (vec![500, 501], true));
    // …pero si ya no hay ninguno, se acabó el hueco.
    c.commands.try_send(UiCommand::LoadNewer(78)).unwrap();
    while !matches!(c.next(), UiUpdate::NewerLoaded { channel: 78 }) {}
    assert_eq!(state(), (vec![500, 501], false));
    let heads: Vec<String> = (0..4).map(|_| heads.recv_timeout(WAIT).unwrap()).collect();
    assert!(
        heads[1].starts_with("get /guilds/77/messages/search?"),
        "{}",
        heads[1]
    );
    assert!(heads[2].contains("/channels/78/messages?") && heads[2].contains("around=500"));
    assert!(heads[3].contains("after=501"), "{}", heads[3]);
    c.stop.shutdown();
    c.thread.join().unwrap();
}
