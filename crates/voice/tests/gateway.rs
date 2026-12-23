use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use dl_voice::{DaveEvent, VoiceAction, VoiceFatal, VoiceSession, protocol};
use serde_json::{Value, json};

const HELLO: &str = r#"{"op":8,"d":{"heartbeat_interval":13750,"v":8}}"#;
const READY: &str = r#"{"op":2,"seq":14,"d":{"ssrc":123,"ip":"8.8.8.8","port":5010,
    "modes":["aead_xchacha20_poly1305_rtpsize","aead_aes256_gcm_rtpsize"],"heartbeat_interval":1}}"#;
const AES: &str = "aead_aes256_gcm_rtpsize";
const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";
const EXTERNAL: IpAddr = IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1));
const ENDPOINT: &str = "us-east-42.discord.media:2048";
const SID: &str = "sesion-de-prueba";
const TOKEN: &str = "token-de-prueba";

fn session() -> VoiceSession {
    VoiceSession::new(
        17,
        42,
        SID.to_owned().into(),
        TOKEN.to_owned().into(),
        ENDPOINT,
    )
    .unwrap()
}

fn connected() -> VoiceSession {
    let mut s = session();
    s.on_text(HELLO);
    s.on_text(READY);
    s
}

fn assert_stopped(s: &mut VoiceSession) {
    assert_eq!(s.heartbeat_interval(), None);
    assert!(s.on_text(HELLO).is_empty());
    assert!(s.on_text(READY).is_empty());
    assert!(s.on_binary(&[0, 1, 25, 3]).is_empty());
    assert!(s.select_protocol(EXTERNAL, 3030).is_none());
    assert!(s.on_heartbeat_due(80).is_empty());
    assert!(s.on_resume_timeout().is_empty());
    assert!(s.on_close(None).is_empty());
}

fn sent(actions: &[VoiceAction]) -> Value {
    let [VoiceAction::SendText(text)] = actions else {
        panic!("se esperaba una trama de texto, recibido {actions:?}");
    };
    serde_json::from_str(text).unwrap()
}

#[test]
fn identify_has_dave_version() {
    let mut s = session();
    assert_eq!(
        sent(&s.on_text(HELLO)),
        json!({"op":0,"d":{
            "server_id":"17","user_id":"42","session_id":SID,"token":TOKEN,
            "max_dave_protocol_version":1, "video":true,
            "streams":[{"type":"video","rid":"100","quality":100}]
        }})
    );
    assert_eq!(s.heartbeat_interval(), Some(Duration::from_millis(13750)));
    assert!(s.on_text(HELLO).is_empty());
}

#[test]
fn identify_has_video_streams() {
    let mut s = session();
    let identify = sent(&s.on_text(HELLO));
    assert_eq!(identify["d"]["video"], true);
    assert_eq!(
        identify["d"]["streams"],
        json!([{"type":"video","rid":"100","quality":100}])
    );
}

#[test]
fn empty_op12_after_ready() {
    let mut s = session();
    s.on_text(HELLO);
    let actions = s.on_text(READY);
    assert_eq!(actions.len(), 2);
    assert_eq!(
        sent(&actions[..1]),
        json!({"op":12,"d":{
        "audio_ssrc":123,"video_ssrc":0,"rtx_ssrc":0,"streams":[]}})
    );
    assert!(matches!(actions[1], VoiceAction::Ready { .. }));
    assert!(s.on_text(READY).is_empty());
}

#[test]
fn go_live_and_session_update() {
    use protocol::VideoMode;
    let mut watch = session().with_video_mode(VideoMode::Watch);
    assert_eq!(sent(&watch.on_text(HELLO))["d"]["streams"], json!([]));
    watch.on_text(READY);
    assert!(watch.set_video(true).is_none());
    let mut s = session().with_video_mode(VideoMode::Screen);
    assert_eq!(sent(&s.on_text(HELLO))["d"]["streams"][0]["type"], "screen");
    assert!(s.set_video(true).is_none());
    let mut ready: Value = serde_json::from_str(READY).unwrap();
    ready["d"]["streams"] = json!([{"type":"screen","ssrc":555}]);
    s.on_text(&ready.to_string());
    let start = sent(&[s.set_video(true).unwrap()]);
    assert_eq!(start["op"], 12);
    assert_eq!(start["d"]["audio_ssrc"], 123);
    assert_eq!(start["d"]["video_ssrc"], 555);
    assert_eq!(start["d"]["rtx_ssrc"], 556);
    let layer = &start["d"]["streams"][0];
    assert_eq!(layer["type"], "screen");
    assert_eq!(layer["active"], true);
    assert_eq!(layer["ssrc"], 555);
    assert_eq!(layer["max_resolution"]["height"], 720);
    assert_eq!(layer["max_framerate"], 30);
    // Go Live a 2K60: el op 12 anuncia lo mismo que codifica el auxiliar.
    s.set_video_limits(protocol::VideoLimits {
        max_bitrate: 10_000_000,
        max_framerate: 60,
        width: 2560,
        height: 1440,
    });
    let layer = &sent(&[s.set_video(true).unwrap()])["d"]["streams"][0];
    assert_eq!(layer["max_resolution"]["width"], 2560);
    assert_eq!(layer["max_resolution"]["height"], 1440);
    assert_eq!(layer["max_framerate"], 60);
    assert_eq!(layer["max_bitrate"], 10_000_000);
    assert_eq!(
        sent(&[s.set_video(false).unwrap()])["d"]["streams"],
        json!([])
    );
    s.select_protocol(EXTERNAL, 3030).unwrap();
    let mut desc: Value = serde_json::from_str(&description(json!(vec![1; 32]))).unwrap();
    desc["d"]["video_codec"] = json!("H264");
    s.on_text(&desc.to_string());
    assert_eq!(s.video_codec(), Some("H264"));
    assert_eq!(
        s.on_text(r#"{"op":14,"d":{"video_codec":"VP8","keyframe_interval":5000}}"#),
        [VoiceAction::SessionUpdate {
            video_codec: Some("VP8".into()),
            keyframe_interval: Some(5000)
        }]
    );
    assert!(s.set_video(true).is_none());
    let update = sent(&[protocol::session_update()]);
    assert_eq!(update["op"], 14);
    assert_eq!(update["d"]["codecs"][1]["name"], "H264");
}

#[test]
fn video_sources_focus_replacement_and_disconnect() {
    let mut s = connected();
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":10,"rtx_ssrc":20,
        "streams":[{"ssrc":10,"rtx_ssrc":20},{"ssrc":30,"rtx_ssrc":31}]}}"#,
    );
    s.on_text(r#"{"op":18,"d":{"user_id":8,"video_ssrc":40,"rtx_ssrc":41}}"#);
    s.on_text(r#"{"op":18,"d":{"user_id":7,"flags":0}}"#);
    assert_eq!(s.video_source(20).unwrap().user, 7);
    assert_eq!(s.video_source(20).unwrap().stream.ssrc, 10);
    assert_eq!(s.video_source(30).unwrap().user, 7);
    assert_eq!(s.video_source(41).unwrap().user, 8);
    assert_eq!(
        sent(&[s.focus_video(Some(30), 921_600)]),
        json!({"op":15,"d":{"10":0,"30":100,"40":0,"any":100,"pixelCounts":{"30":921_600}}})
    );
    s.on_text(r#"{"op":12,"d":{"user_id":7,"video_ssrc":0,"streams":[]}}"#);
    for ssrc in [0, 10, 20, 30, 31] {
        assert!(s.video_source(ssrc).is_none());
    }
    assert_eq!(
        sent(&[s.focus_video(None, 0)])["d"],
        json!({"40":0,"any":100})
    );
    s.on_text(r#"{"op":13,"d":{"user_id":"8"}}"#);
    assert!(s.video_source(40).is_none());
    assert!(s.video_source(41).is_none());
}

#[test]
fn a_paused_camera_can_still_be_asked_for() {
    let mut s = connected();
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":10,"rtx_ssrc":11,
        "streams":[{"ssrc":10,"rtx_ssrc":11,"active":false}]}}"#,
    );
    assert_eq!(s.video_source(11).unwrap().stream.ssrc, 10);
    assert_eq!(
        sent(&[s.focus_video(Some(10), 0)])["d"],
        json!({"10":100,"any":100})
    );
    // Con otra capa activa, la parada no cuenta.
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":10,
        "streams":[{"ssrc":10,"active":false},{"ssrc":30,"active":true}]}}"#,
    );
    assert!(s.video_source(10).is_none());
    assert_eq!(s.video_source(30).unwrap().user, 7);
    // Apagada: `video_ssrc` a 0 y la capa inactiva.
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":0,
        "streams":[{"ssrc":10,"active":false}]}}"#,
    );
    assert!(s.video_source(10).is_none());
}

#[test]
fn best_simulcast_layer_can_arrive_after_the_first_three() {
    let mut s = connected();
    s.on_text(
        r#"{"op":12,"d":{"user_id":7,"streams":[
        {"ssrc":10,"quality":10},{"ssrc":20,"quality":20},
        {"ssrc":30,"quality":30},{"ssrc":40,"quality":100}]}}"#,
    );
    assert_eq!(s.video_of(7).unwrap().ssrc, 40);
    assert!(s.video_source(10).is_none());
}

#[test]
fn the_best_simulcast_layer_is_chosen() {
    let mut s = connected();
    // La capa reducida tiene el SSRC más bajo: antes se elegía esa.
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":10,"streams":[
        {"ssrc":10,"rtx_ssrc":11,"rid":"50","quality":50,"active":true},
        {"ssrc":12,"rtx_ssrc":13,"rid":"100","quality":100,"active":true}]}}"#,
    );
    assert_eq!(s.video_of(7).unwrap().ssrc, 12);
    // Solo se emite la reducida.
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":10,"streams":[
        {"ssrc":10,"quality":50,"active":true},
        {"ssrc":12,"quality":100,"active":false}]}}"#,
    );
    assert_eq!(s.video_of(7).unwrap().ssrc, 10);
    // Las dos en pausa y sin capa principal reconocible: se pide la mejor.
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","video_ssrc":99,"streams":[
        {"ssrc":10,"quality":50,"active":false},
        {"ssrc":12,"quality":100,"active":false}]}}"#,
    );
    assert!(s.video_of(7).is_some());
    s.on_text(
        r#"{"op":12,"d":{"user_id":"7","streams":[
        {"ssrc":10,"quality":50,"active":false},
        {"ssrc":12,"quality":100,"active":false}]}}"#,
    );
    assert_eq!(s.video_of(7).unwrap().ssrc, 12);
}

#[test]
fn new_video_user_evicts_oldest_pair_only() {
    let mut s = connected();
    for id in 1..=26 {
        let frame = json!({"op":12,"d":{"user_id":id,"video_ssrc":id*10}});
        s.on_text(&frame.to_string());
    }
    assert!(s.video_source(10).is_none() && s.video_source(11).is_none());
    assert_eq!(s.video_source(20).unwrap().user, 2);
    assert_eq!(s.video_source(261).unwrap().user, 26);
}

#[test]
fn sources_capped() {
    let mut s = connected();
    let actions = s.on_text(
        r#"{"op":12,"d":{"user_id":1,"video_ssrc":50,
        "streams":[{"ssrc":10},{"ssrc":20},{"ssrc":30},{"ssrc":40}]}}"#,
    );
    assert!(matches!(&actions[..], [VoiceAction::Video { streams, .. }] if streams.len() == 3));
    for id in [10, 11, 20, 21, 30, 31] {
        assert_eq!(s.video_source(id).unwrap().user, 1);
    }
    for id in [40, 41, 50, 51] {
        assert!(s.video_source(id).is_none());
    }

    for user in 2..=25 {
        let msg = json!({"op":18,"d":{"user_id":user,"video_ssrc":user * 100}});
        s.on_text(&msg.to_string());
        assert_eq!(s.video_source(user * 100).unwrap().user, u64::from(user));
    }
    let extra = r#"{"op":12,"d":{"user_id":26,"video_ssrc":2600}}"#;
    s.on_text(extra);
    for id in [10, 11, 20, 21, 30, 31] {
        assert!(s.video_source(id).is_none());
    }
    assert_eq!(s.video_source(2600).unwrap().user, 26);
    // La reutilización de un SSRC elimina la pareja anterior y deja sitio
    // al nuevo participante sin expulsar innecesariamente a otro.
    s.on_text(r#"{"op":18,"d":{"user_id":27,"video_ssrc":301}}"#);
    assert!(s.video_source(300).is_none());
    assert_eq!(s.video_source(301).unwrap().user, 27);
    assert_eq!(s.video_source(200).unwrap().user, 2);
    s.on_text(r#"{"op":13,"d":{"user_id":27}}"#);
    s.on_text(r#"{"op":12,"d":{"user_id":1,"video_ssrc":60}}"#);
    assert_eq!(s.video_source(61).unwrap().user, 1);
    assert_eq!(s.video_source(200).unwrap().user, 2);
}

#[test]
fn heartbeat_carries_seq_ack() {
    let mut s = session();
    s.on_text(HELLO);
    for (t, seq) in [(100, -1), (101, 14), (102, 0x1234), (103, 65535), (104, 0)] {
        match t {
            101 => {
                s.on_text(READY);
            }
            102 => {
                s.on_binary(&[0x12, 0x34, 25, 7]);
            }
            103 => {
                s.on_text(r#"{"op":99,"seq":65535,"d":null}"#);
            }
            104 => {
                s.on_binary(&[0, 0, 25, 8]);
            }
            _ => {}
        }
        assert_eq!(
            sent(&s.on_heartbeat_due(t)),
            json!({"op":3,"d":{"t":t,"seq_ack":seq}})
        );
        assert!(
            s.on_text(&json!({"op":6,"d":{"t":t}}).to_string())
                .is_empty()
        );
    }
}

#[test]
fn numbered_speaking_without_user_still_advances_seq() {
    let mut s = connected();
    // Ejemplo de Buffered Resume. No hay usuario al que atribuir el SSRC.
    assert!(
        s.on_text(r#"{"op":5,"seq":31,"d":{"speaking":0,"delay":0,"ssrc":110}}"#)
            .is_empty()
    );
    assert_eq!(sent(&s.on_heartbeat_due(18))["d"]["seq_ack"], 31);
}

#[test]
fn invalid_hello_and_stale_ack_do_not_keep_socket_alive() {
    let mut s = session();
    for ms in [0, 999, 600_001] {
        s.on_text(&json!({"op":8,"d":{"heartbeat_interval":ms}}).to_string());
        assert_eq!(s.heartbeat_interval(), None);
        assert!(s.on_heartbeat_due(10).is_empty());
    }
    s.on_text(r#"{"op":8,"d":{"heartbeat_interval":13750.0}}"#);
    s.on_text(READY);
    assert_eq!(s.heartbeat_interval(), Some(Duration::from_millis(13750)));
    s.on_heartbeat_due(11);
    s.on_text(r#"{"op":6,"d":{"t":10}}"#);
    assert_eq!(s.on_heartbeat_due(12), [VoiceAction::Resume]);
    assert!(s.on_heartbeat_due(13).is_empty());
}

#[test]
fn resume_after_drop() {
    let mut s = connected();
    assert!(s.select_protocol(EXTERNAL, 3030).is_some());
    s.on_binary(&[0xab, 0xcd, 25, 5]);
    assert_eq!(s.on_close(None), [VoiceAction::Resume]);
    assert_eq!(s.heartbeat_interval(), None);
    assert_eq!(
        sent(&s.on_text(HELLO)),
        json!({"op":7,"d":{
            "server_id":"17","session_id":SID,"token":TOKEN,"seq_ack":43981
        }})
    );
    assert!(s.on_text(r#"{"op":9,"d":null}"#).is_empty());
    assert!(s.select_protocol(EXTERNAL, 3030).is_none());
    s.on_text(r#"{"op":13,"seq":43982,"d":{"user_id":"33"}}"#);
    assert_eq!(s.on_close(Some(1006)), [VoiceAction::Resume]);
    assert_eq!(
        sent(&s.on_text_at(HELLO, s.retry_at().unwrap()))["d"]["seq_ack"],
        43982
    );
    // Otro corte antes de Resumed obliga a empezar de cero.
    assert_eq!(s.on_close(None), [VoiceAction::Reconnect]);
    assert_stopped(&mut s);
}

#[test]
fn resume_timeout_requires_resumed_even_with_heartbeat_ack() {
    let mut s = connected();
    s.on_close(None);
    assert_eq!(sent(&s.on_text(HELLO))["op"], 7);
    s.on_heartbeat_due(765);
    s.on_text(r#"{"op":6,"d":{"t":765}}"#);
    assert_eq!(s.on_resume_timeout(), [VoiceAction::Reconnect]);
    assert_stopped(&mut s);
}

#[test]
fn resumed_accepts_any_payload() {
    for frame in [
        r#"{"op":9}"#,
        r#"{"op":9,"d":null}"#,
        r#"{"op":9,"d":{}}"#,
        r#"{"op":9,"d":[1]}"#,
        r#"{"op":9,"d":"ok"}"#,
        r#"{"op":9,"d":0}"#,
        r#"{"op":9,"d":false}"#,
    ] {
        let mut s = connected();
        assert_eq!(s.on_close(None), [VoiceAction::Resume]);
        assert_eq!(sent(&s.on_text(HELLO))["op"], 7);
        assert!(s.on_text(frame).is_empty());
        assert!(s.on_resume_timeout().is_empty(), "{frame}");
        assert_eq!(sent(&s.on_heartbeat_due(767))["d"]["seq_ack"], 14);
    }
}

#[test]
fn invalid_or_expired_session_reconnects_from_scratch() {
    for code in [4006, 4009] {
        let mut s = connected();
        assert_eq!(s.on_close(Some(code)), [VoiceAction::Reconnect]);
        assert_stopped(&mut s);
    }
}

#[test]
fn network_loss_and_server_crash_try_resume_once_only_when_active() {
    for code in [None, Some(1006), Some(3999), Some(4015)] {
        assert_eq!(session().on_close(code), [VoiceAction::Reconnect]);
        let mut s = connected();
        assert_eq!(s.on_close(code), [VoiceAction::Resume]);
        assert_eq!(sent(&s.on_text(HELLO))["op"], 7);
        assert_eq!(s.on_close(code), [VoiceAction::Reconnect]);
        assert_stopped(&mut s);
    }
}

#[test]
fn other_voice_closes_reconnect_without_resuming() {
    for code in [4000, 4001, 4002, 4003, 4005, 4011, 4013, 4018, 4023, 4999] {
        let mut s = connected();
        assert_eq!(s.on_close(Some(code)), [VoiceAction::Reconnect], "{code}");
        assert_stopped(&mut s);
    }
}

#[test]
fn close_4017_is_fatal_dave() {
    assert_eq!(
        connected().on_close(Some(4017)),
        [VoiceAction::Fatal(VoiceFatal::DaveRequired)]
    );
}

#[test]
fn fatal_closes_never_retry() {
    for (code, reason) in [
        (4004, VoiceFatal::Authentication),
        (4012, VoiceFatal::UnknownProtocol),
        (4014, VoiceFatal::Disconnected),
        (4016, VoiceFatal::UnknownEncryptionMode),
        (4017, VoiceFatal::DaveRequired),
        (4020, VoiceFatal::BadRequest),
        (4021, VoiceFatal::RateLimited),
        (4022, VoiceFatal::Disconnected),
    ] {
        let mut s = connected();
        assert_eq!(
            s.on_close(Some(code)),
            [VoiceAction::Fatal(reason)],
            "{code}"
        );
        assert_stopped(&mut s);
    }
}

#[test]
fn endpoint_allow_list() {
    for host in [ENDPOINT, "VOICE.DISCORD.MEDIA", "a.b.discord.media:65535"] {
        let s = VoiceSession::new(17, 42, SID.to_owned().into(), TOKEN.to_owned().into(), host)
            .unwrap();
        assert_eq!(s.url(), format!("wss://{host}/?v=8"));
    }
    // Desde 2026 Discord añade una ruta al endpoint (observado en vivo).
    for (host, url) in [
        (
            "snam.discord.media:443/123456789012345678",
            "wss://snam.discord.media:443/123456789012345678?v=8",
        ),
        (
            "a.discord.media/x-1_b/2",
            "wss://a.discord.media/x-1_b/2?v=8",
        ),
    ] {
        let s = VoiceSession::new(17, 42, SID.to_owned().into(), TOKEN.to_owned().into(), host)
            .unwrap();
        assert_eq!(s.url(), url);
    }
    for bad in [
        "",
        "discord.media",
        ".discord.media",
        "evildiscord.media",
        "v.discord.media.example",
        "wss://x.discord.media",
        "a..discord.media",
        "-x.discord.media",
        "x-.discord.media",
        "x.discord.media.",
        "x.discord.media/",
        "x.discord.media:443/a/../b",
        "x.discord.media:443/a//b",
        "x.discord.media:443/a.b",
        "x.discord.media:443/%41",
        "x.discord.media:443/a?v=1",
        "x.discord.media:443/123/",
        "x.discord.media?q",
        "x.discord.media#part",
        "v@x.discord.media",
        "x.discord.media@bad.test",
        "x\\.discord.media",
        "x%2e.discord.media",
        "v\n.discord.media",
        "é.discord.media",
        "x.discord.media:",
        "x.discord.media:0",
        "x.discord.media:65536",
        "x.discord.media:+80",
        "x.discord.media:443:80",
        &format!("{}.discord.media", "x".repeat(64)),
        &format!("{}discord.media", "abcd.".repeat(50)),
    ] {
        assert!(
            VoiceSession::new(17, 42, SID.to_owned().into(), TOKEN.to_owned().into(), bad).is_err(),
            "{bad:?}"
        );
    }
}

#[test]
fn ready_selects_udp_once_and_prefers_aes() {
    let mut s = session();
    s.on_text(HELLO);
    assert!(s.select_protocol(EXTERNAL, 3030).is_none());
    assert_eq!(
        s.on_text(READY).last(),
        Some(&VoiceAction::Ready {
            ssrc: 123,
            ip: "8.8.8.8".parse().unwrap(),
            port: 5010,
            modes: vec![XCHACHA.into(), AES.into()],
            video: None,
        })
    );
    assert!(s.select_protocol(EXTERNAL, 0).is_none());
    let action = s.select_protocol(EXTERNAL, 3030).unwrap();
    assert_eq!(
        sent(&[action]),
        json!({"op":1,"d":{"protocol":"udp",
        "data":{"address":"1.1.1.1","port":3030,"mode":AES},
        "codecs":[{"name":"opus","type":"audio","priority":1000,"payload_type":120},
        {"name":"H264","type":"video","priority":3000,"payload_type":101,
         "rtx_payload_type":102,"encode":true,"decode":true}]}})
    );
    s.on_text(READY);
    assert!(s.select_protocol(EXTERNAL, 3030).is_none());
}

#[test]
fn select_falls_back_only_to_xchacha() {
    for (mode, supported) in [(XCHACHA, true), ("xsalsa20_poly1305", false)] {
        let mut s = session();
        s.on_text(HELLO);
        s.on_text(
            &json!({"op":2,"d":{"ssrc":1,"ip":"2606:4700:4700::1111","port":5010,"modes":[mode]}})
                .to_string(),
        );
        let select = s.select_protocol(EXTERNAL, 4400);
        if supported {
            assert_eq!(sent(&[select.unwrap()])["d"]["data"]["mode"], XCHACHA);
        } else {
            assert!(select.is_none());
        }
    }
}

fn description(key: Value) -> String {
    json!({"op":4,"d":{"secret_key":key,"mode":AES,"dave_protocol_version":1}}).to_string()
}

#[test]
fn requires_explicit_dave_and_rejects_downgrade() {
    for frame in [
        json!({"op":4,"d":{"secret_key":vec![7;32],"mode":AES}}),
        json!({"op":4,"d":{"secret_key":vec![7;32],"mode":AES,"dave_protocol_version":0}}),
        json!({"op":21,"d":{"transition_id":11,"protocol_version":0}}),
        json!({"op":24,"d":{"epoch":2,"protocol_version":0}}),
    ] {
        let mut s = connected();
        s.select_protocol(EXTERNAL, 1234).unwrap();
        assert_eq!(
            s.on_text(&frame.to_string()),
            [VoiceAction::Fatal(VoiceFatal::DaveRequired)]
        );
        assert_stopped(&mut s);
    }
}

#[test]
fn transport_installed_only_once_even_after_resume() {
    let mut s = connected();
    s.select_protocol(EXTERNAL, 1234).unwrap();
    let first = description(json!(vec![7; 32]));
    assert!(matches!(
        s.on_text(&first).as_slice(),
        [VoiceAction::SessionDescription { .. }]
    ));
    assert!(s.on_text(&first).is_empty());
    assert_eq!(s.on_close(None), [VoiceAction::Resume]);
    s.on_text(HELLO);
    s.on_text(r#"{"op":9}"#);
    assert!(s.on_text(&description(json!(vec![8; 32]))).is_empty());
    assert!(s.on_text(&first).is_empty());
}

#[test]
fn pending_retry_cannot_dispatch_mls_before_hello() {
    let mut s = connected();
    let now = Instant::now();
    s.on_close_at(None, now);
    s.on_text_at(HELLO, now);
    s.on_text_at(r#"{"op":9}"#, now);
    assert_eq!(s.on_close_at(None, now), [VoiceAction::Resume]);
    assert!(s.on_binary(&[0, 99, 25, 3]).is_empty());
    let at = s.retry_at().unwrap();
    assert_eq!(sent(&s.on_text_at(HELLO, at))["d"]["seq_ack"], 14);
}

#[test]
fn early_text_neither_consumes_attempts_nor_changes_resume_state() {
    let mut s = connected();
    let now = Instant::now();
    assert_eq!(s.on_close_at(None, now), [VoiceAction::Resume]);
    assert_eq!(sent(&s.on_text_at(HELLO, now))["op"], 7);
    s.on_text_at(r#"{"op":9}"#, now);
    assert_eq!(s.on_close_at(None, now), [VoiceAction::Resume]);
    let at = s.retry_at().unwrap();
    assert!(at > now);
    for _ in 0..10 {
        assert!(s.on_text_at(HELLO, now).is_empty());
        assert!(s.on_text_at(r#"{"op":9,"seq":99}"#, now).is_empty());
    }
    assert_eq!(s.retry_at(), Some(at));
    assert_eq!(s.heartbeat_interval(), None);
    let resume = sent(&s.on_text_at(HELLO, at));
    assert_eq!(resume["op"], 7);
    assert_eq!(resume["d"]["seq_ack"], 14);
    s.on_text_at(r#"{"op":9}"#, at);
    assert_eq!(s.on_close_at(None, at), [VoiceAction::Resume]);
    assert_backoff(at, s.retry_at().unwrap(), 4);
}

fn assert_backoff(now: Instant, at: Instant, seconds: u64) {
    let delay = at.duration_since(now);
    assert!(
        (Duration::from_millis(800 * seconds)..=Duration::from_millis(1200 * seconds))
            .contains(&delay),
        "espera {delay:?}, base {seconds} s"
    );
}

#[test]
fn rapid_resumes_exhaust_the_session_budget() {
    let mut s = connected();
    let mut now = Instant::now();
    for delay in [0, 2, 4, 8, 16] {
        assert_eq!(s.on_close_at(None, now), [VoiceAction::Resume]);
        let at = s.retry_at().unwrap();
        assert_backoff(now, at, delay);
        now = at;
        assert_eq!(sent(&s.on_text_at(HELLO, now))["op"], 7);
        s.on_text_at(r#"{"op":9}"#, now);
    }
    assert_eq!(
        s.on_close_at(None, now),
        [VoiceAction::Fatal(VoiceFatal::RateLimited)]
    );
    assert_stopped(&mut s);
}

#[test]
fn ten_spaced_drops_resume_immediately_after_stable_service() {
    let mut s = connected();
    let mut now = Instant::now();
    for _ in 0..10 {
        assert_eq!(s.on_close_at(None, now), [VoiceAction::Resume]);
        assert_eq!(s.retry_at(), Some(now));
        assert_eq!(sent(&s.on_text_at(HELLO, now))["op"], 7);
        s.on_text_at(r#"{"op":9}"#, now);
        now += Duration::from_secs(600);
    }
}

#[test]
fn only_stable_service_refills_one_attempt_per_ten_minutes() {
    let budget = dl_voice::RetryBudget::default();
    let mut now = Instant::now();
    for attempt in 0..5 {
        // El tiempo desconectado, incluso entre fallos externos, no cuenta.
        now += Duration::from_secs(1800);
        let at = budget.schedule_reconnect(now).unwrap();
        assert_backoff(now, at, 1 << attempt);
        now = at;
    }
    let mut s = session().with_retry_budget(budget.clone());
    s.on_text_at(HELLO, now);
    s.on_text_at(READY, now);
    s.select_protocol(EXTERNAL, 1234).unwrap();
    now += Duration::from_secs(1800);
    s.on_text_at(&description(json!(vec![8; 32])), now);
    now += Duration::from_secs(1199);
    assert_eq!(s.on_close_at(None, now), [VoiceAction::Resume]);
    let at = s.retry_at().unwrap();
    assert_backoff(now, at, 16);
    assert!(
        budget
            .schedule_reconnect(at + Duration::from_secs(600))
            .is_none()
    );
}

#[test]
fn retry_delay_varies_between_calls() {
    let now = Instant::now();
    let mut delays = std::collections::HashSet::new();
    for _ in 0..16 {
        let at = dl_voice::RetryBudget::default()
            .schedule_reconnect(now)
            .unwrap();
        assert_backoff(now, at, 1);
        delays.insert(at);
    }
    assert!(delays.len() > 1);
}

#[test]
fn full_negotiation_and_external_failures_share_the_same_budget() {
    let budget = dl_voice::RetryBudget::default();
    let mut now = Instant::now();
    let first = budget.schedule_reconnect(now).unwrap();
    assert_backoff(now, first, 1);
    now = first;
    for delay in [2, 4, 8, 16] {
        let mut s = session().with_retry_budget(budget.clone());
        assert_eq!(sent(&s.on_text_at(HELLO, now))["op"], 0);
        s.on_text_at(READY, now);
        s.select_protocol(EXTERNAL, 1234).unwrap();
        assert!(matches!(
            s.on_text_at(&description(json!(vec![8; 32])), now)
                .as_slice(),
            [VoiceAction::SessionDescription { .. }]
        ));
        assert_eq!(s.on_close_at(Some(4006), now), [VoiceAction::Reconnect]);
        let mut early = session().with_retry_budget(budget.clone());
        assert!(early.on_text_at(HELLO, now).is_empty());
        let at = budget.retry_at().unwrap();
        assert_backoff(now, at, delay);
        now = at;
    }
    assert_eq!(budget.schedule_reconnect(now), None);
    let mut s = session().with_retry_budget(budget);
    s.on_text_at(HELLO, now);
    s.on_text_at(READY, now);
    assert_eq!(
        s.on_close_at(None, now),
        [VoiceAction::Fatal(VoiceFatal::RateLimited)]
    );
}

#[test]
#[cfg(any(
    feature = "test-server-release",
    all(feature = "test-server", debug_assertions)
))]
fn opted_in_dependency_accepts_ipv6_loopback() {
    let mut fake = session().with_test_server();
    let local = READY.replace("8.8.8.8", "::1");
    fake.on_text(HELLO);
    assert!(matches!(
        fake.on_text(&local).last(),
        Some(VoiceAction::Ready { .. })
    ));
    assert!(fake.select_protocol("::1".parse().unwrap(), 5010).is_some());
}

#[test]
fn invalid_ready_port_stops_identification_explicitly() {
    for port in [-1, 0, 53, 123, 1023, 65536] {
        let mut s = session();
        s.on_text(HELLO);
        let ready = json!({"op":2,"d":{"ssrc":1,"ip":"8.8.8.8","port":port,"modes":[AES]}});
        assert_eq!(
            s.on_text(&ready.to_string()),
            [VoiceAction::Fatal(VoiceFatal::BadRequest)],
            "{port}"
        );
        assert_stopped(&mut s);
    }
}

#[test]
fn discovery_and_select_accept_low_external_ports_but_never_zero() {
    let mut packet = dl_voice::ip_discovery_request(123);
    packet[1] = 2;
    packet[8..15].copy_from_slice(b"1.1.1.1");
    for port in [1u16, 53, 1023, 1024] {
        let mut s = connected();
        assert!(s.select_protocol(EXTERNAL, 0).is_none());
        assert!(s.parse_ip_discovery(&packet).is_none());
        packet[72..].copy_from_slice(&port.to_be_bytes());
        assert_eq!(
            dl_voice::parse_ip_discovery(&packet),
            Some((EXTERNAL, port))
        );
        let (address, found) = s.parse_ip_discovery(&packet).unwrap();
        let action = s.select_protocol(address, found).unwrap();
        assert_eq!(sent(&[action])["d"]["data"]["port"], port);
        packet[72..].fill(0);
    }
}

#[test]
fn udp_normalizes_mapped_addresses_and_filters_local_select() {
    let mut s = session();
    let ready = json!({"op":2,"d":{"ssrc":1,"ip":"::ffff:8.8.8.8","port":5010,"modes":[AES]}});
    assert!(matches!(
        s.on_text(&ready.to_string()).last(),
        Some(VoiceAction::Ready {
            ip: IpAddr::V4(_),
            ..
        })
    ));
    assert!(
        s.select_protocol("10.0.0.1".parse().unwrap(), 3030)
            .is_none()
    );
    assert!(
        s.select_protocol("8.8.8.8".parse().unwrap(), 1024)
            .is_some()
    );
}

#[test]
fn ready_rejects_oversized_mode_lists() {
    let mut s = session();
    s.on_text(HELLO);
    let mut ready: Value = serde_json::from_str(READY).unwrap();
    ready["d"]["modes"] = json!(vec![AES; 65]);
    assert!(matches!(
        s.on_text(&ready.to_string()).as_slice(),
        [VoiceAction::Fatal(VoiceFatal::BadRequest)]
    ));
}

#[test]
fn oversized_stream_lists_are_rejected_before_updating_sources() {
    let mut s = connected();
    let frame = json!({"op":12,"d":{"user_id":42,"streams":vec![json!({"ssrc":30}); 65]}});
    assert!(s.on_text(&frame.to_string()).is_empty());
    assert!(s.video_source(30).is_none());
}

#[test]
fn ready_rejects_non_public_udp_destinations() {
    for ip in [
        "localhost",
        "999.0.0.1",
        "0.1.2.3",
        "127.0.0.1",
        "10.1.2.3",
        "172.17.1.1",
        "192.168.5.6",
        "100.64.0.1",
        "169.254.169.254",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "198.18.0.1",
        "198.51.100.3",
        "203.0.113.5",
        "224.1.2.3",
        "240.1.2.3",
        "255.255.255.255",
        "::",
        "::1",
        "fc00::1",
        "fe80::2",
        "fec0::1",
        "ff02::1",
        "::ffff:127.0.0.1",
        "::10.1.2.3",
        "64:ff9b::a00:1",
        "2001:db8::1",
        "2001:2::1",
        "2002:7f00:1::",
        "3fff::1",
    ] {
        let mut s = session();
        let ready = json!({"op":2,"d":{"ssrc":1,"ip":ip,"port":5010,"modes":[AES]}});
        s.on_text(HELLO);
        assert_eq!(
            s.on_text(&ready.to_string()),
            [VoiceAction::Fatal(VoiceFatal::BadRequest)],
            "{ip}"
        );
        assert_stopped(&mut s);
    }
}

#[test]
fn too_many_clients_in_one_announcement_rejected() {
    let mut s = connected();
    let frame = json!({"op":11,"d":{"user_ids":vec![42;257]}});
    assert!(s.on_text(&frame.to_string()).is_empty());
}

#[test]
fn unsupported_dave_version_stops_the_session() {
    for version in [2, 65535, 65536] {
        let mut s = connected();
        s.select_protocol(EXTERNAL, 1234);
        s.on_heartbeat_due(10);
        let frame = json!({"op":4,"d":{
            "secret_key": vec![42; 32], "mode": AES, "dave_protocol_version": version
        }});
        assert_eq!(
            s.on_text(&frame.to_string()),
            [VoiceAction::Fatal(VoiceFatal::UnsupportedDaveVersion)],
            "{version}"
        );
        assert_stopped(&mut s);
    }
}

#[test]
fn description_must_match_selected_mode() {
    let mut s = session();
    s.on_text(HELLO);
    let valid = description(json!(vec![42; 32]));
    assert!(s.on_text(&valid).is_empty());
    s.on_text(READY);
    assert!(s.on_text(&valid).is_empty());
    s.select_protocol(EXTERNAL, 1234);
    for mode in [XCHACHA, "xsalsa20_poly1305", ""] {
        assert!(s.on_text(&valid.replace(AES, mode)).is_empty());
    }
    assert!(matches!(
        s.on_text(&valid).as_slice(),
        [VoiceAction::SessionDescription { .. }]
    ));
}

#[test]
fn session_description_requires_exactly_32_bytes() {
    let mut s = connected();
    s.select_protocol(EXTERNAL, 1234);
    for key in [
        json!(vec![1; 31]),
        json!(vec![1; 33]),
        json!(vec![-1; 32]),
        json!(vec![256; 32]),
        json!(vec![1.5; 32]),
        json!(null),
        json!("abcdefgh"),
    ] {
        assert!(s.on_text(&description(key)).is_empty());
    }
    assert_eq!(
        s.on_text(&description(json!(vec![255; 32]))),
        [VoiceAction::SessionDescription {
            mode: AES.into(),
            secret_key: [255; 32].into(),
            dave_version: 1,
            video_codec: None,
            keyframe_interval: None
        }]
    );
}

#[test]
fn secret_key_not_in_debug() {
    let mut s = session();
    let id = s.on_text(HELLO);
    s.on_text(READY);
    s.select_protocol(EXTERNAL, 1234);
    let desc = s.on_text(&description(json!(vec![237; 32])));
    let event = DaveEvent::ExternalSender(vec![237; 9]);
    let binary = protocol::key_package(&[237; 9]).unwrap();
    s.on_close(None);
    let resume = s.on_text(HELLO);
    let [VoiceAction::SessionDescription { secret_key, .. }] = desc.as_slice() else {
        panic!("se esperaba SessionDescription");
    };
    let _: &dyn zeroize::ZeroizeOnDrop = secret_key;
    for output in [
        format!("{secret_key:?}"),
        format!("{secret_key:#?}"),
        format!("{s:?} {id:?} {desc:?} {event:?} {binary:?} {resume:?}"),
        format!("{s:#?} {id:#?} {desc:#?} {event:#?} {binary:#?} {resume:#?}"),
    ] {
        for secret in [SID, TOKEN, "237", "secret_key"] {
            assert!(!output.contains(secret));
        }
    }
}
