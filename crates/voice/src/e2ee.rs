//! DAVE v1 para la voz. El llamador entrega los ops 4, 5 y 13 por separado
//! y pasa cada `VoiceAction::Dave` a [`E2ee::handle`].
//!
//! Si la aplicación instala un subscriber de `tracing`, debe incluir el filtro
//! `davey=off`. La versión 0.2.1 registra el código de privacidad en debug.
//! [`E2ee::handle`] solo silencia los eventos de su hilo durante la llamada.

use std::{
    collections::{HashMap, VecDeque},
    fmt,
    num::NonZeroU16,
    time::{Duration, Instant},
};

use davey::{
    Codec, DAVE_PROTOCOL_VERSION, DaveSession, MediaType, OPUS_SILENCE_PACKET,
    ProposalsOperationType, errors::SetExternalSenderError,
};
use zeroize::Zeroizing;

use crate::{DaveEvent, ProposalOperation, VoiceAction, VoiceFatal, protocol, video_rtp};

const MAX_PENDING_TRANSITIONS: usize = 32;
const TRANSITION_TTL: Duration = Duration::from_secs(10);
// davey 0.2.1 solo guarda id -> versión y no permite cancelar un id. En v1
// todos los ids vigentes apuntan al mismo grupo MLS. Usar una sola entrada
// interna y validar los ids de la SFU aquí, incluso si llegan ops 22 tardíos.
const DAVE_PENDING_ID: u16 = 1;

#[derive(Default)]
struct PendingTransitions {
    recent: HashMap<u16, Instant>,
    // El TTL libera cupo, pero davey aún puede ejecutar la transición. Guardar
    // un bit por id u16 solo si alguno vence (8 KiB como máximo por grupo).
    expired: Option<Box<[u64; 1024]>>,
    invalidated: bool,
}

impl PendingTransitions {
    fn retire(&mut self, expired: impl Fn(Instant) -> bool) {
        self.recent.retain(|&id, prepared| {
            if !expired(*prepared) {
                return true;
            }
            let bits = self.expired.get_or_insert_with(|| Box::new([0; 1024]));
            bits[usize::from(id / 64)] |= 1 << (id % 64);
            false
        });
    }

    fn invalidate(&mut self) {
        self.retire(|_| true);
        self.invalidated = self.expired.is_some();
    }

    fn is_empty(&self) -> bool {
        self.recent.is_empty() && self.expired.is_none()
    }

    fn contains(&self, id: u16) -> bool {
        self.recent.contains_key(&id)
            || self
                .expired
                .as_ref()
                .is_some_and(|bits| bits[usize::from(id / 64)] & (1 << (id % 64)) != 0)
    }
}

struct SendingEpoch {
    members: Vec<u64>,
    privacy_code: Zeroizing<String>,
}

#[derive(PartialEq, Eq)]
enum Negotiation {
    AwaitingDescription,
    Dave,
    Stopped,
}

/// Una sesión DAVE por canal o Go Live. El transporte nunca sustituye a DAVE.
pub struct E2ee {
    session: DaveSession,
    recognized: Vec<u64>,
    speakers: HashMap<u32, u64>,
    speaker_order: VecDeque<(u32, u64)>,
    sending: Option<SendingEpoch>,
    pending: PendingTransitions,
    negotiation: Negotiation,
    package_sent: bool,
}

impl fmt::Debug for E2ee {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("E2ee").finish_non_exhaustive()
    }
}

impl E2ee {
    /// Devuelve None si no se pudo generar la identidad de la sesión.
    pub fn new(user_id: u64, channel_id: u64) -> Option<Self> {
        let version = NonZeroU16::new(DAVE_PROTOCOL_VERSION)?;
        Some(Self {
            session: DaveSession::new(version, user_id, channel_id, None).ok()?,
            recognized: vec![user_id],
            speakers: HashMap::new(),
            speaker_order: VecDeque::new(),
            sending: None,
            pending: PendingTransitions::default(),
            negotiation: Negotiation::AwaitingDescription,
            package_sent: false,
        })
    }

    /// Op 4. Si el op 25 ya produjo el paquete, conservarlo al negociar v1.
    pub fn on_session_description(&mut self, dave_version: u16) -> Vec<VoiceAction> {
        if self.negotiation == Negotiation::Stopped {
            return Vec::new();
        }
        if let Some(reason) = protocol::invalid_dave_version(dave_version.into()) {
            self.negotiation = Negotiation::Stopped;
            return vec![VoiceAction::Fatal(reason)];
        }
        self.negotiation = Negotiation::Dave;
        if self.package_sent {
            return Vec::new();
        }
        self.handle(DaveEvent::PrepareEpoch {
            epoch: 1,
            protocol_version: dave_version,
        })
    }

    /// Op 5. Solo un SSRC de audio por usuario. No autoriza altas MLS.
    pub fn on_speaking(&mut self, user: u64, ssrc: u32) {
        if self.speakers.get(&ssrc) == Some(&user) {
            return;
        }
        self.remove_speaker(user);
        if self.speakers.remove(&ssrc).is_some() {
            self.speaker_order.retain(|&(old, _)| old != ssrc);
        }
        if self.speaker_order.len() == protocol::MAX_IDENTITIES
            && let Some((old, _)) = self.speaker_order.pop_front()
        {
            self.speakers.remove(&old);
        }
        self.speaker_order.push_back((ssrc, user));
        self.speakers.insert(ssrc, user);
    }

    fn remove_speaker(&mut self, user: u64) {
        if let Some(i) = self.speaker_order.iter().position(|&(_, id)| id == user)
            && let Some((ssrc, _)) = self.speaker_order.remove(i)
        {
            self.speakers.remove(&ssrc);
        }
    }

    fn has_established_group(&self) -> bool {
        self.session
            .epoch()
            .is_some_and(|epoch| epoch.as_u64() != 0)
    }

    // Una propuesta validada antes de una expulsión aún puede aparecer
    // en un commit posterior. Comprobar también el grupo que recibió la clave.
    fn recognized_group(&self) -> Option<Vec<u64>> {
        let mut members = Vec::new();
        for member in self.session.group()?.members() {
            let bytes = member.credential.serialized_content().try_into().ok()?;
            let user = u64::from_be_bytes(bytes);
            if members.len() == protocol::MAX_IDENTITIES || !self.recognized.contains(&user) {
                return None;
            }
            members.push(user);
        }
        Some(members)
    }

    fn forget_member(&mut self, user: u64) {
        self.remove_speaker(user);
        if self
            .sending
            .as_ref()
            .is_some_and(|key| key.members.contains(&user))
        {
            self.sending = None;
        }
        if !self.pending.is_empty()
            && self.session.group().is_some_and(|group| {
                group
                    .members()
                    .any(|m| m.credential.serialized_content() == user.to_be_bytes())
            })
        {
            // Un op 22 de este grupo exige recuperación, incluso si el usuario
            // vuelve a aparecer en la lista antes de que llegue.
            self.pending.invalidate();
        }
    }

    /// Op 13. Dejar de aceptar audio y nuevas propuestas para ese usuario.
    pub fn on_client_disconnect(&mut self, user: u64) {
        if user != self.session.user_id()
            && let Some(i) = self.recognized.iter().position(|&id| id == user)
        {
            self.recognized.remove(i);
            self.forget_member(user);
        } else {
            self.remove_speaker(user);
        }
    }

    /// Para filtrar los SSRC antes de descifrar con [`crate::Transport::open_known`].
    pub fn user_for_ssrc(&self, ssrc: u32) -> Option<u64> {
        self.speakers.get(&ssrc).copied()
    }

    /// Op 11 y señalización DAVE. Las acciones salen en orden de envío.
    pub fn handle(&mut self, event: DaveEvent) -> Vec<VoiceAction> {
        self.handle_at(event, Instant::now())
    }

    fn handle_at(&mut self, event: DaveEvent, now: Instant) -> Vec<VoiceAction> {
        if self.negotiation == Negotiation::Stopped {
            return Vec::new();
        }
        self.pending
            .retire(|prepared| now.saturating_duration_since(prepared) >= TRANSITION_TTL);
        let actions = self.process(event, now);
        if actions
            .iter()
            .any(|a| matches!(a, VoiceAction::Fatal(_) | VoiceAction::Reconnect))
        {
            self.negotiation = Negotiation::Stopped;
        }
        actions
    }

    fn process(&mut self, event: DaveEvent, now: Instant) -> Vec<VoiceAction> {
        // davey 0.2.1 incluye el código de privacidad en debug. Silenciar
        // también los eventos internos durante esta llamada, solo en este hilo.
        let _guard = tracing::dispatcher::set_default(&tracing::Dispatch::none());
        match event {
            DaveEvent::ClientsConnect { user_ids } => {
                if user_ids.len() > protocol::MAX_IDENTITIES {
                    return vec![VoiceAction::Fatal(VoiceFatal::RateLimited)];
                }
                for id in user_ids {
                    if self.recognized.contains(&id) {
                        continue;
                    }
                    // La primera posición siempre corresponde al usuario local.
                    if self.recognized.len() == protocol::MAX_IDENTITIES {
                        let oldest = self.recognized.remove(1);
                        self.forget_member(oldest);
                    }
                    self.recognized.push(id);
                }
            }
            DaveEvent::PrepareTransition {
                transition_id,
                protocol_version,
            } => {
                return self.prepare(transition_id, protocol_version, now);
            }
            DaveEvent::ExecuteTransition { transition_id } => {
                if !self.pending.contains(transition_id) {
                    return Vec::new();
                }
                if self.pending.invalidated
                    || !self.has_established_group()
                    || !matches!(self.session.execute_transition(DAVE_PENDING_ID), Ok(true))
                {
                    return self.recover(transition_id);
                }
                self.activate();
            }
            DaveEvent::PrepareEpoch {
                epoch,
                protocol_version,
            } => {
                if let Some(reason) = protocol::invalid_dave_version(protocol_version.into()) {
                    return vec![VoiceAction::Fatal(reason)];
                }
                // Una época posterior conserva el grupo. En v1 no hay otra
                // versión MLS compatible a la que migrar.
                if epoch == 1 {
                    return vec![self.reinit()];
                }
            }
            DaveEvent::ExternalSender(sender) => {
                match self.session.set_external_sender(&sender) {
                    Ok(()) if !self.package_sent => {
                        return vec![self.key_package()];
                    }
                    Ok(()) | Err(SetExternalSenderError::AlreadyInGroup) => {}
                    // davey borra el grupo pendiente antes de leer el reemplazo.
                    // Si ya enviamos op 26, no quedaría grupo para las propuestas.
                    Err(_) if self.package_sent => return vec![VoiceAction::Reconnect],
                    Err(_) => {}
                }
            }
            DaveEvent::Proposals {
                operation,
                proposals,
            } => {
                let kind = match operation {
                    ProposalOperation::Append => ProposalsOperationType::APPEND,
                    ProposalOperation::Revoke => ProposalsOperationType::REVOKE,
                };
                match self
                    .session
                    .process_proposals(kind, &proposals, Some(&self.recognized))
                {
                    Ok(Some(reply)) => {
                        // Los op 27 pueden acumular propuestas de distintas
                        // listas de altas antes de que se confirme el grupo.
                        if self.session.group().is_some_and(|group| {
                            group.pending_commit().is_some_and(|commit| {
                                let retained = group
                                    .members()
                                    .count()
                                    .saturating_sub(commit.remove_proposals().count());
                                retained + commit.add_proposals().count() > protocol::MAX_IDENTITIES
                            })
                        }) {
                            return vec![VoiceAction::Fatal(VoiceFatal::RateLimited)];
                        }
                        let action =
                            protocol::commit_welcome(&reply.commit, reply.welcome.as_deref());
                        return vec![action.unwrap_or(VoiceAction::Reconnect)];
                    }
                    Ok(None) => {}
                    // El op 27 aún no trae un ID de transición.
                    Err(_) => return self.recover(0),
                }
            }
            DaveEvent::AnnounceCommit {
                transition_id,
                commit,
            } => {
                match self.session.process_commit(&commit) {
                    Ok(true) => return self.prepare_group(transition_id, now),
                    // Sin grupo o pendiente de Welcome. El commit no iba dirigido a nosotros.
                    Ok(false) => {}
                    Err(_) => return self.recover(transition_id),
                }
            }
            DaveEvent::Welcome {
                transition_id,
                welcome,
            } => {
                if self
                    .session
                    .process_welcome(&welcome, Some(&self.recognized))
                    .is_err()
                {
                    return self.recover(transition_id);
                }
                return self.prepare_group(transition_id, now);
            }
        }
        Vec::new()
    }

    fn key_package(&mut self) -> VoiceAction {
        let Ok(package) = self.session.create_key_package() else {
            return VoiceAction::Reconnect;
        };
        self.package_sent = true;
        protocol::key_package(&package).unwrap_or(VoiceAction::Reconnect)
    }

    fn reinit(&mut self) -> VoiceAction {
        // Con el mismo usuario y canal se conservan las claves de audio y,
        // si ya llegó el op 25, se vuelve a crear el grupo pendiente.
        let version = self.session.protocol_version();
        let user = self.session.user_id();
        let channel = self.session.channel_id();
        if self.session.reinit(version, user, channel, None).is_err() {
            return VoiceAction::Reconnect;
        }
        // davey olvida su id interno al reiniciar. Hasta el siguiente commit
        // o Welcome, un op 22 conocido debe avisar del fallo y cortar el envío.
        self.pending.invalidate();
        self.key_package()
    }

    fn recover(&mut self, id: u16) -> Vec<VoiceAction> {
        // Ante un fallo MLS no reutilizar la clave antigua para emitir.
        self.sending = None;
        self.pending = PendingTransitions::default();
        vec![protocol::invalid_commit_welcome(id), self.reinit()]
    }

    fn prepare_group(&mut self, id: u16, now: Instant) -> Vec<VoiceAction> {
        // Un commit o Welcome ya aplicado sustituye a la época preparada,
        // independientemente del orden numérico de los ids (u16).
        self.pending = PendingTransitions::default();
        self.prepare(id, DAVE_PROTOCOL_VERSION, now)
    }

    fn prepare(&mut self, id: u16, version: u16, now: Instant) -> Vec<VoiceAction> {
        if let Some(reason) = protocol::invalid_dave_version(version.into()) {
            return vec![VoiceAction::Fatal(reason)];
        }
        if id != 0
            && self.pending.recent.len() == MAX_PENDING_TRANSITIONS
            && !self.pending.recent.contains_key(&id)
        {
            return vec![VoiceAction::Fatal(VoiceFatal::RateLimited)];
        }
        if self.has_established_group() {
            let Some(members) = self.recognized_group() else {
                return self.recover(id);
            };
            // Una baja MLS puede preceder al op 13. La clave anterior solo
            // sigue protegiendo al grupo si no se retiró a ningún receptor.
            if let Some(key) = &self.sending
                && key.members.iter().any(|member| !members.contains(member))
            {
                self.sending = None;
            }
        }
        let internal_id = if id == 0 { 0 } else { DAVE_PENDING_ID };
        if self
            .session
            .prepare_transition(internal_id, version)
            .is_err()
        {
            return self.recover(id);
        }
        // El ID cero se aplica dentro de prepare_transition, sin ops 23 y 22.
        if id == 0 {
            self.activate();
            return Vec::new();
        }
        self.pending.recent.entry(id).or_insert(now);
        vec![protocol::transition_ready(id)]
    }

    fn activate(&mut self) {
        self.pending = PendingTransitions::default();
        self.sending = None;
        if self.has_established_group()
            && let Some(members) = self.recognized_group()
            && let Some(code) = self.session.voice_privacy_code()
        {
            self.sending = Some(SendingEpoch {
                members,
                privacy_code: Zeroizing::new(code.to_owned()),
            });
        }
    }

    /// Protección efectiva de la clave de envío, incluso al preparar un alta.
    /// Una baja que afecte a esa clave suspende el envío hasta el relevo.
    pub fn is_e2ee_active(&self) -> bool {
        self.negotiation == Negotiation::Dave
            && self.sending.is_some()
            && self.session.can_encrypt()
    }

    /// Código de 30 dígitos del grupo en uso. Nunca incluirlo en logs.
    pub fn privacy_code(&self) -> Option<String> {
        if !self.is_e2ee_active() {
            return None;
        }
        // davey actualiza su código al preparar, antes de cambiar la clave.
        Some(self.sending.as_ref()?.privacy_code.to_string())
    }

    /// Escribe una trama para el transporte. Si falla, deja la salida vacía.
    pub fn encrypt_opus(&mut self, opus: &[u8], out: &mut Vec<u8>) -> bool {
        out.clear();
        if opus.is_empty() || self.negotiation == Negotiation::Stopped {
            return false;
        }
        if opus == OPUS_SILENCE_PACKET {
            out.extend_from_slice(opus);
            return true;
        }
        if !self.is_e2ee_active()
            || self
                .session
                .encrypt_into(MediaType::AUDIO, Codec::OPUS, opus, out)
                .is_err()
        {
            out.clear();
            return false;
        }
        true
    }

    /// Una AU H.264 Annex B antes de fragmentar. davey determina los rangos
    /// autenticados en claro (SPS, PPS, SEI y cabeceras hasta el PPS ID).
    pub fn encrypt_video(&mut self, frame: &[u8], out: &mut Vec<u8>) -> bool {
        self.encrypt_video_as(video_rtp::Codec::H264, frame, out)
    }
    pub fn encrypt_video_as(
        &mut self,
        format: video_rtp::Codec,
        frame: &[u8],
        out: &mut Vec<u8>,
    ) -> bool {
        use video_rtp::Codec as Format;
        let codec = match format {
            Format::H264 => Codec::H264,
            Format::Hevc => Codec::H265,
            Format::Av1 => Codec::AV1,
        };
        out.clear();
        if !self.is_e2ee_active() || !format.valid(frame) {
            return false;
        }
        if self
            .session
            .encrypt_into(MediaType::VIDEO, codec, frame, out)
            .is_err()
            || out.len() > video_rtp::MAX_FRAME
            || (format != Format::Av1 && !out.starts_with(&[0, 0, 0, 1]))
        {
            out.clear();
            return false;
        }
        true
    }

    /// Tras reensamblar, con el tráiler intacto y todos los prefijos de cuatro bytes.
    pub fn decrypt_video(&mut self, user_id: u64, frame: &[u8], out: &mut Vec<u8>) -> bool {
        if frame.len() > video_rtp::MAX_FRAME
            || !self.decrypt_media(user_id, MediaType::VIDEO, frame, out)
            || !video_rtp::valid_frame(out)
        {
            out.clear();
            return false;
        }
        true
    }

    /// Descifra el audio del usuario asociado al SSRC. Nunca se reintenta
    /// como audio en claro una trama DAVE que falle la autenticación.
    pub fn decrypt(&mut self, user_id: u64, packet: &[u8], out: &mut Vec<u8>) -> bool {
        self.decrypt_media(user_id, MediaType::AUDIO, packet, out)
    }

    fn decrypt_media(
        &mut self,
        user_id: u64,
        media: MediaType,
        packet: &[u8],
        out: &mut Vec<u8>,
    ) -> bool {
        out.clear();
        if self.negotiation == Negotiation::Stopped
            || packet.is_empty()
            || !self.recognized.contains(&user_id)
        {
            return false;
        }
        if media == MediaType::AUDIO && packet == OPUS_SILENCE_PACKET {
            out.extend_from_slice(packet);
            return true;
        }
        if self.negotiation != Negotiation::Dave {
            return false;
        }
        out.resize(packet.len(), 0);
        let len = self
            .session
            .decrypt_into(user_id, media, packet, out)
            .unwrap_or(0);
        out.truncate(len);
        len != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmls::prelude::{tls_codec::Serialize, *};
    use openmls_basic_credential::SignatureKeyPair;
    use openmls_rust_crypto::OpenMlsRustCrypto;
    use serde_json::{Value, json};

    const CHANNEL: u64 = 700;
    const A: u64 = 101;
    const B: u64 = 202;
    const OPUS: &[u8] = &[0xf8, 1, 2, 3, 4, 5, 6, 7];
    const FIRST: u16 = 513;

    // La SFU solo usa los mensajes públicos, sin acceder al grupo local.
    struct Sfu(SignatureKeyPair);

    impl Sfu {
        fn new() -> Self {
            let suite = Ciphersuite::MLS_128_DHKEMP256_AES128GCM_SHA256_P256;
            Self(
                SignatureKeyPair::new(suite.signature_algorithm())
                    .ok()
                    .unwrap(),
            )
        }

        fn sender(&self) -> DaveEvent {
            let credential = BasicCredential::new(b"test-sfu".to_vec());
            let sender = ExternalSender::new(self.0.public().into(), credential.into());
            DaveEvent::ExternalSender(sender.tls_serialize_detached().unwrap())
        }

        fn add(&self, epoch: u64, package: &[u8]) -> Vec<u8> {
            let provider = OpenMlsRustCrypto::default();
            let member = KeyPackageIn::tls_deserialize_exact_bytes(package)
                .ok()
                .unwrap()
                .validate(provider.crypto(), ProtocolVersion::Mls10)
                .ok()
                .unwrap();
            let proposal = ExternalProposal::new_add::<OpenMlsRustCrypto>(
                member,
                GroupId::from_slice(&CHANNEL.to_be_bytes()),
                GroupEpoch::from(epoch),
                &self.0,
                SenderExtensionIndex::new(0),
            )
            .ok()
            .unwrap();
            let bytes = proposal.tls_serialize_detached().unwrap();
            VLBytes::new(bytes).tls_serialize_detached().unwrap()
        }

        fn commit(
            &self,
            a: &mut E2ee,
            package: &[u8],
            transition_id: u16,
        ) -> (DaveEvent, DaveEvent) {
            let (commit, welcome) = split_reply(a.handle(append(self.add(0, package))));
            (
                DaveEvent::AnnounceCommit {
                    transition_id,
                    commit,
                },
                DaveEvent::Welcome {
                    transition_id,
                    welcome,
                },
            )
        }

        fn prepare(&self, id: u16) -> (E2ee, E2ee) {
            let (mut a, mut b) = self.prepare_before_description(id);
            for member in [&mut a, &mut b] {
                assert!(member.on_session_description(1).is_empty());
                assert!(!member.is_e2ee_active());
            }
            (a, b)
        }

        fn prepare_before_description(&self, id: u16) -> (E2ee, E2ee) {
            let mut a = client(A, B);
            let mut b = client(B, A);
            let first = binary(a.handle(self.sender()), 26);
            let second = binary(b.handle(self.sender()), 26);
            assert!(first != second);
            let (commit, welcome) = self.commit(&mut a, &second, id);
            text(&a.handle(commit), 23, id);
            text(&b.handle(welcome), 23, id);
            (a, b)
        }

        fn active(&self) -> (E2ee, E2ee) {
            let (mut a, mut b) = self.prepare(FIRST);
            execute(&mut a, FIRST);
            execute(&mut b, FIRST);
            (a, b)
        }
    }

    fn client(user: u64, peer: u64) -> E2ee {
        let mut client = E2ee::new(user, CHANNEL).unwrap();
        assert!(
            client
                .handle(DaveEvent::ClientsConnect {
                    user_ids: vec![peer]
                })
                .is_empty()
        );
        client
    }

    fn binary(actions: Vec<VoiceAction>, opcode: u8) -> Vec<u8> {
        let [VoiceAction::SendBinary(bytes)] = actions.as_slice() else {
            panic!("se esperaba un único mensaje binario op {opcode}");
        };
        assert!(bytes.len() > 1 && bytes[0] == opcode);
        bytes[1..].to_vec()
    }

    fn append(proposals: Vec<u8>) -> DaveEvent {
        DaveEvent::Proposals {
            operation: ProposalOperation::Append,
            proposals,
        }
    }

    fn split_reply(actions: Vec<VoiceAction>) -> (Vec<u8>, Vec<u8>) {
        let mut reply = binary(actions, 28);
        let (_, welcome) = MlsMessageIn::tls_deserialize_bytes(&reply).ok().unwrap();
        assert!(!welcome.is_empty());
        let welcome = reply.split_off(reply.len() - welcome.len());
        (reply, welcome)
    }

    fn text(actions: &[VoiceAction], opcode: u8, id: u16) {
        let [VoiceAction::SendText(message)] = actions else {
            panic!("se esperaba un único mensaje JSON op {opcode}");
        };
        let data = serde_json::from_str::<Value>(message).ok();
        assert!(data == Some(json!({"op":opcode, "d":{"transition_id":id}})));
    }

    fn execute(session: &mut E2ee, transition_id: u16) {
        assert!(
            session
                .handle(DaveEvent::ExecuteTransition { transition_id })
                .is_empty()
        );
    }

    fn recovery(mut actions: Vec<VoiceAction>, id: u16) -> Vec<u8> {
        assert_eq!(actions.len(), 2);
        text(&actions[..1], 31, id);
        binary(actions.split_off(1), 26)
    }

    fn new_group(session: &mut E2ee) -> Vec<u8> {
        binary(
            session.handle(DaveEvent::PrepareEpoch {
                epoch: 1,
                protocol_version: 1,
            }),
            26,
        )
    }

    fn protected(session: &mut E2ee) -> Vec<u8> {
        let mut packet = Vec::new();
        assert!(session.encrypt_opus(OPUS, &mut packet));
        assert!(packet != OPUS && packet.ends_with(&[0xfa, 0xfa]));
        packet
    }

    #[test]
    fn pending_transitions_cannot_grow_for_the_whole_session() {
        let mut a = client(A, B);
        for id in 1..=32 {
            prepare_id(&mut a, id);
        }
        assert_eq!(
            a.handle(DaveEvent::PrepareTransition {
                transition_id: 33,
                protocol_version: 1
            }),
            [VoiceAction::Fatal(VoiceFatal::RateLimited)]
        );
    }

    fn prepare_id(session: &mut E2ee, id: u16) {
        text(
            &session.handle(DaveEvent::PrepareTransition {
                transition_id: id,
                protocol_version: 1,
            }),
            23,
            id,
        );
    }

    #[test]
    fn expired_preparations_free_capacity_and_allow_late_execute_in_same_group() {
        let (mut a, _) = Sfu::new().prepare(1);
        for id in 2..=32 {
            prepare_id(&mut a, id);
        }
        let now = Instant::now() + Duration::from_secs(11);
        let actions = a.handle_at(
            DaveEvent::PrepareTransition {
                transition_id: 33,
                protocol_version: 1,
            },
            now,
        );
        text(&actions, 23, 33);
        assert!(
            a.handle_at(DaveEvent::ExecuteTransition { transition_id: 34 }, now)
                .is_empty()
        );
        assert!(!a.is_e2ee_active());
        assert!(
            a.handle_at(DaveEvent::ExecuteTransition { transition_id: 1 }, now)
                .is_empty()
        );
        assert!(a.is_e2ee_active());
    }

    #[test]
    fn executing_latest_transition_retires_older_ids_across_wrap() {
        let (mut a, mut b) = Sfu::new().active();
        for id in 1..=40 {
            prepare_id(&mut a, u16::MAX - (id - 1));
            prepare_id(&mut a, id);
            execute(&mut a, id);
            assert!(a.is_e2ee_active());
            assert!(b.decrypt(A, &protected(&mut a), &mut Vec::new()));
        }
    }

    #[test]
    fn latest_commit_supersedes_unexecuted_commit() {
        let sfu = Sfu::new();
        let (mut a, mut b) = sfu.prepare(5);
        let mut c = client(303, A);
        let package = binary(c.handle(sfu.sender()), 26);
        let proposals = sfu.add(1, &package);
        for member in [&mut a, &mut b] {
            member.handle(DaveEvent::ClientsConnect {
                user_ids: vec![303],
            });
        }
        let (commit, _) = split_reply(a.handle(append(proposals.clone())));
        binary(b.handle(append(proposals)), 28);
        let now = Instant::now() + Duration::from_secs(11);
        for member in [&mut a, &mut b] {
            let actions = member.handle_at(
                DaveEvent::AnnounceCommit {
                    transition_id: 6,
                    commit: commit.clone(),
                },
                now,
            );
            text(&actions, 23, 6);
        }
        assert!(
            b.handle_at(DaveEvent::ExecuteTransition { transition_id: 5 }, now)
                .is_empty()
        );
        assert!(!b.is_e2ee_active());
        execute(&mut a, 6);
        execute(&mut b, 6);
        assert!(a.is_e2ee_active());
        assert!(b.decrypt(A, &protected(&mut a), &mut Vec::new()));
        assert!(a.privacy_code() == b.privacy_code());
    }

    fn prepare_addition(sfu: &Sfu, a: &mut E2ee) -> E2ee {
        let mut c = client(303, A);
        c.handle(DaveEvent::ClientsConnect { user_ids: vec![B] });
        let package = binary(c.handle(sfu.sender()), 26);
        assert!(c.on_session_description(1).is_empty());
        a.handle(DaveEvent::ClientsConnect {
            user_ids: vec![303],
        });
        let (commit, welcome) = split_reply(a.handle(append(sfu.add(1, &package))));
        text(
            &a.handle(DaveEvent::AnnounceCommit {
                transition_id: 5,
                commit,
            }),
            23,
            5,
        );
        text(
            &c.handle(DaveEvent::Welcome {
                transition_id: 5,
                welcome,
            }),
            23,
            5,
        );
        execute(&mut c, 5);
        c
    }

    #[test]
    fn adding_a_member_keeps_the_old_key_and_code_until_execute() {
        let sfu = Sfu::new();
        let (mut a, mut b) = sfu.active();
        let code = a.privacy_code().unwrap();
        let mut c = prepare_addition(&sfu, &mut a);
        assert!(a.is_e2ee_active());
        assert!(a.privacy_code().as_ref() == Some(&code));
        assert!(b.decrypt(A, &protected(&mut a), &mut Vec::new()));
        let mut frame = Vec::new();
        assert!(a.encrypt_video(video_rtp::fixture_frames()[0], &mut frame));
        assert!(frame.ends_with(&[0xfa, 0xfa]));
        execute(&mut a, 5);
        assert!(a.privacy_code().unwrap() != code);
        assert!(!b.decrypt(A, &protected(&mut a), &mut Vec::new()));
        assert!(c.decrypt(A, &protected(&mut a), &mut Vec::new()));
    }

    #[test]
    fn late_execute_after_an_intervening_event_switches_to_the_new_key() {
        let sfu = Sfu::new();
        let (mut a, _) = sfu.active();
        let mut c = prepare_addition(&sfu, &mut a);
        let now = Instant::now() + Duration::from_secs(11);
        assert!(
            a.handle_at(
                DaveEvent::ClientsConnect {
                    user_ids: vec![404]
                },
                now
            )
            .is_empty()
        );
        assert!(!c.decrypt(A, &protected(&mut a), &mut Vec::new()));
        assert!(
            a.handle_at(DaveEvent::ExecuteTransition { transition_id: 5 }, now)
                .is_empty()
        );
        assert!(c.decrypt(A, &protected(&mut a), &mut Vec::new()));
        assert!(a.privacy_code() == c.privacy_code());
    }

    #[test]
    fn late_execute_after_the_joiner_disconnects_recovers_instead_of_sending() {
        let sfu = Sfu::new();
        let (mut a, _) = sfu.active();
        prepare_addition(&sfu, &mut a);
        a.on_client_disconnect(303);
        assert!(a.is_e2ee_active());
        let now = Instant::now() + Duration::from_secs(11);
        recovery(
            a.handle_at(DaveEvent::ExecuteTransition { transition_id: 5 }, now),
            5,
        );
        assert!(!a.encrypt_opus(OPUS, &mut Vec::new()));
        assert!(!a.encrypt_video(video_rtp::fixture_frames()[0], &mut Vec::new()));
        assert!(a.privacy_code().is_none());
    }

    #[test]
    fn epoch_restart_frees_capacity_but_still_recovers_a_late_execute() {
        let (mut a, _) = Sfu::new().active();
        for id in 1..=32 {
            prepare_id(&mut a, id);
        }
        new_group(&mut a);
        prepare_id(&mut a, 33);
        let now = Instant::now() + Duration::from_secs(11);
        recovery(
            a.handle_at(DaveEvent::ExecuteTransition { transition_id: 1 }, now),
            1,
        );
        assert!(!a.is_e2ee_active());
    }

    #[test]
    fn late_execute_without_an_established_group_requests_recovery() {
        let (mut a, _) = Sfu::new().active();
        new_group(&mut a);
        prepare_id(&mut a, u16::MAX);
        let now = Instant::now() + Duration::from_secs(11);
        recovery(
            a.handle_at(
                DaveEvent::ExecuteTransition {
                    transition_id: u16::MAX,
                },
                now,
            ),
            u16::MAX,
        );
        assert!(!a.is_e2ee_active());
        execute(&mut a, u16::MAX);
    }

    #[test]
    fn mls_removal_retires_the_old_key_even_before_disconnect() {
        let sfu = Sfu::new();
        let (mut a, mut b) = sfu.active();
        let proposal = ExternalProposal::new_remove::<OpenMlsRustCrypto>(
            LeafNodeIndex::new(1),
            GroupId::from_slice(&CHANNEL.to_be_bytes()),
            GroupEpoch::from(1),
            &sfu.0,
            SenderExtensionIndex::new(0),
        )
        .unwrap();
        let bytes = VLBytes::new(proposal.tls_serialize_detached().unwrap());
        let commit = binary(
            a.handle(append(bytes.tls_serialize_detached().unwrap())),
            28,
        );
        text(
            &a.handle(DaveEvent::AnnounceCommit {
                transition_id: 6,
                commit,
            }),
            23,
            6,
        );
        assert!(!a.is_e2ee_active());
        assert!(!a.encrypt_opus(OPUS, &mut Vec::new()));
        assert!(a.privacy_code().is_none());
        a.on_client_disconnect(B);
        execute(&mut a, 6);
        assert!(a.is_e2ee_active());
        assert!(!b.decrypt(A, &protected(&mut a), &mut Vec::new()));
    }

    #[test]
    fn established_group_still_requires_an_explicit_description() {
        let (mut a, _) = Sfu::new().prepare_before_description(20);
        execute(&mut a, 20);
        let mut out = Vec::new();
        assert!(!a.encrypt_opus(OPUS, &mut out));
        assert!(a.privacy_code().is_none());
        assert!(a.on_session_description(1).is_empty());
        assert!(a.is_e2ee_active());
        assert!(a.encrypt_opus(OPUS, &mut out));
    }

    #[test]
    fn rejected_version_blocks_both_media_even_with_old_keys() {
        for version in [0, 2] {
            let (mut a, _) = Sfu::new().active();
            let actions = a.handle(DaveEvent::PrepareTransition {
                transition_id: 17,
                protocol_version: version,
            });
            let mut out = vec![9];
            assert!(!a.encrypt_opus(OPUS, &mut out));
            assert!(out.is_empty());
            assert!(!a.encrypt_video(video_rtp::fixture_frames()[0], &mut out));
            assert!(out.is_empty());
            assert!(!a.decrypt(B, OPUS, &mut out));
            assert!(!a.is_e2ee_active());
            assert!(a.privacy_code().is_none());
            assert!(matches!(actions.as_slice(), [VoiceAction::Fatal(_)]));
            execute(&mut a, 17);
            assert!(!a.encrypt_opus(OPUS, &mut out));
        }
    }

    #[test]
    fn no_video_on_v0_description() {
        let mut a = client(A, B);
        let actions = a.on_session_description(0);
        let mut out = vec![7];
        assert!(!a.encrypt_video(video_rtp::fixture_frames()[0], &mut out));
        assert!(out.is_empty());
        assert!(!a.encrypt_opus(OPUS, &mut out));
        assert_eq!(actions, [VoiceAction::Fatal(VoiceFatal::DaveRequired)]);
    }

    #[test]
    fn new_epoch_keeps_protected_sending_until_a_member_disconnects() {
        let (mut a, mut b) = Sfu::new().active();
        new_group(&mut a);
        assert!(a.is_e2ee_active());
        assert!(b.decrypt(A, &protected(&mut a), &mut Vec::new()));
        a.on_client_disconnect(B);
        assert!(!a.is_e2ee_active());
        assert!(a.privacy_code().is_none());
        let mut out = vec![7];
        assert!(!a.encrypt_opus(OPUS, &mut out));
        assert!(out.is_empty());
    }

    #[test]
    fn evicting_a_group_member_suspends_sending_until_membership_changes() {
        let (mut a, _) = Sfu::new().active();
        assert!(a.is_e2ee_active());
        a.handle(DaveEvent::ClientsConnect {
            user_ids: (1000..1255).collect(),
        });
        assert!(!a.is_e2ee_active());
        assert!(a.privacy_code().is_none());
        assert!(!a.encrypt_opus(OPUS, &mut Vec::new()));
    }

    #[test]
    fn commit_cannot_readmit_a_peer_evicted_after_its_proposal() {
        let sfu = Sfu::new();
        let mut a = client(A, B);
        let mut b = client(B, A);
        binary(a.handle(sfu.sender()), 26);
        assert!(a.on_session_description(1).is_empty());
        let package = binary(b.handle(sfu.sender()), 26);
        let (commit, _) = sfu.commit(&mut a, &package, 0);
        a.handle(DaveEvent::ClientsConnect {
            user_ids: (1000..1255).collect(),
        });
        let actions = a.handle(commit);
        assert!(!a.is_e2ee_active());
        assert!(!actions.is_empty());
    }

    #[test]
    fn roster_evicts_oldest_peer_and_preserves_self() {
        let mut a = client(A, B);
        a.on_speaking(B, 2);
        for id in 1000..1255 {
            a.handle(DaveEvent::ClientsConnect {
                user_ids: vec![id, id],
            });
        }
        let mut out = Vec::new();
        assert!(!a.decrypt(B, &OPUS_SILENCE_PACKET, &mut out));
        assert_eq!(a.user_for_ssrc(2), None);
        for id in [A, 1000, 1254] {
            assert!(a.decrypt(id, &OPUS_SILENCE_PACKET, &mut out));
        }
    }

    #[test]
    fn speaking_evicts_oldest_after_replacement_and_ssrc_collision() {
        let mut a = client(A, B);
        a.on_speaking(9, 1);
        a.on_speaking(9, 2);
        a.on_speaking(10, 2);
        for id in 1000..1256 {
            a.on_speaking(id, id as u32);
        }
        assert_eq!(a.user_for_ssrc(1), None);
        assert_eq!(a.user_for_ssrc(2), None);
        assert_eq!(a.user_for_ssrc(1000), Some(1000));
        assert_eq!(a.user_for_ssrc(1255), Some(1255));
    }

    #[test]
    fn hardware_video_ranges() {
        use crate::video_rtp::Codec as Format;
        let (mut a, mut b) = Sfu::new().active();
        let mut wire = Vec::new();
        let mut clear = Vec::new();
        for (codec, prefix) in [
            (Format::Hevc, &[0u8, 0, 0, 1, 38, 1][..]),
            (Format::Av1, &[0x30][..]),
        ] {
            let mut frame = prefix.to_vec();
            frame.extend_from_slice(&[7; 64]);
            assert!(a.encrypt_video_as(codec, &frame, &mut wire));
            assert!(wire.starts_with(prefix));
            assert_ne!(&wire[prefix.len()..frame.len()], &frame[prefix.len()..]);
            assert!(b.decrypt_media(A, MediaType::VIDEO, &wire, &mut clear));
            assert_eq!(clear, frame);
        }
    }

    #[test]
    fn video_dave_roundtrip() {
        use crate::{
            RtpHeader,
            video_rtp::{Depacketizer, fixture_frames, is_keyframe, packetize},
        };
        let input = fixture_frames()[0];
        assert_eq!(input.len(), 29904);
        let mut idr = Vec::new();
        // En este IDR los únicos prefijos largos son los de SPS y PPS.
        for (i, &byte) in input.iter().enumerate() {
            if i >= 37 && input[i..].starts_with(&[0, 0, 1]) {
                idr.push(0);
            }
            idr.push(byte);
        }
        let (mut a, mut b) = Sfu::new().active();
        let mut encrypted = Vec::new();
        assert!(a.encrypt_video(input, &mut encrypted));
        assert!(is_keyframe(&encrypted));
        assert_eq!(&encrypted[..750], &idr[..750]);
        assert_ne!(&encrypted[800..820], &idr[800..820]);
        assert!(encrypted.ends_with(&[0xfa, 0xfa]));
        let mut rx = Depacketizer::new(7, 9);
        let mut tx = crate::Transport::new("aead_aes256_gcm_rtpsize", [0x42; 32]).unwrap();
        let transport = crate::Transport::new("aead_aes256_gcm_rtpsize", [0x42; 32]).unwrap();
        let stream = protocol::VideoSsrc {
            ssrc: 9,
            rtx_ssrc: Some(10),
        };
        let mut wire = Vec::new();
        let mut payload = Vec::new();
        let mut assembled = None;
        packetize(
            RtpHeader {
                seq: 20,
                ts: 9000,
                ssrc: 9,
            },
            &encrypted,
            |p| {
                tx.seal_video(p, &mut wire)?;
                assert!(wire.len() <= 1200);
                assembled = rx.push(transport.open_video(&wire, stream, &mut payload)?);
                Some(())
            },
        )
        .unwrap();
        let mut received = assembled.unwrap();
        assert!(received == encrypted);
        let mut clear = Vec::new();
        assert!(!b.decrypt_video(999, &received, &mut clear));
        received[6] ^= 1;
        assert!(!b.decrypt_video(A, &received, &mut clear));
        assert!(clear.is_empty());
        received[6] ^= 1;
        assert!(b.decrypt_video(A, &received, &mut clear));
        assert!(clear == idr);
        assert!(!b.decrypt_video(A, &received, &mut clear));
        assert!(clear.is_empty());
        assert!(!b.decrypt_video(A, &OPUS_SILENCE_PACKET, &mut clear));
        assert!(!a.encrypt_video(&[], &mut encrypted));
        assert!(encrypted.is_empty());
    }

    #[test]
    fn handshake_two_members() {
        let (mut a, mut b) = Sfu::new().active();
        let code = a.privacy_code().unwrap();
        assert!(code.len() == 30 && code.bytes().all(|digit| digit.is_ascii_digit()));
        assert!(b.privacy_code().as_ref() == Some(&code));

        let mut packet = Vec::with_capacity(256);
        let mut clear = Vec::with_capacity(256);
        let buffers = (packet.as_ptr(), clear.as_ptr());
        for _ in 0..3 {
            assert!(a.encrypt_opus(OPUS, &mut packet));
            assert!(packet.ends_with(&[0xfa, 0xfa]));
            assert!(!b.decrypt(999, &packet, &mut clear));
            assert!(b.decrypt(A, &packet, &mut clear));
            assert!(clear == OPUS);
            assert!(!b.decrypt(A, &packet, &mut clear)); // repetición
            assert!(clear.is_empty());
            assert_eq!((packet.as_ptr(), clear.as_ptr()), buffers);
        }
        assert!(a.decrypt(B, &protected(&mut b), &mut clear));
        assert!(clear == OPUS);
        assert!(!b.decrypt(A, OPUS, &mut clear));
        assert!(clear.is_empty());
        assert!(!a.encrypt_opus(&[], &mut packet));
        assert!(packet.is_empty());
    }

    #[test]
    fn invalid_commit_recovers() {
        let sfu = Sfu::new();
        let (mut a, mut b) = sfu.active();
        let actions = b.handle(DaveEvent::AnnounceCommit {
            transition_id: 42,
            commit: vec![0xff],
        });
        let next = recovery(actions, 42);
        assert!(b.privacy_code().is_none());
        // La recuperación no debe reutilizar la clave de envío antigua.
        let mut clear = Vec::new();
        assert!(!b.is_e2ee_active());
        assert!(!b.encrypt_opus(OPUS, &mut clear));
        assert!(b.decrypt(A, &protected(&mut a), &mut clear));
        assert!(!b.decrypt(A, OPUS, &mut clear));

        // La SFU intenta reincorporar a B. Un Welcome truncado también exige
        // op 31 y otro paquete de un solo uso, sin repetir el op 25.
        new_group(&mut a);
        let (_, mut bad) = sfu.commit(&mut a, &next, 43);
        let DaveEvent::Welcome { welcome, .. } = &mut bad else {
            unreachable!()
        };
        welcome.pop();
        let fresh = recovery(b.handle(bad), 43);
        assert!(fresh != next);

        new_group(&mut a);
        let (commit, welcome) = sfu.commit(&mut a, &fresh, 44);
        text(&a.handle(commit), 23, 44);
        text(&b.handle(welcome), 23, 44);
        execute(&mut a, 44);
        execute(&mut b, 44);
        assert!(b.decrypt(A, &protected(&mut a), &mut clear));
        assert!(clear == OPUS);
    }

    #[test]
    fn recovered_client_can_commit() {
        let sfu = Sfu::new();
        let (mut a, mut b) = sfu.active();
        let actions = a.handle(DaveEvent::AnnounceCommit {
            transition_id: 42,
            commit: vec![0xff],
        });
        recovery(actions, 42);

        // Sin repetir op 25 ni op 24 en A, la SFU le pide incorporar a B.
        let (commit, welcome) = sfu.commit(&mut a, &new_group(&mut b), 43);
        text(&a.handle(commit), 23, 43);
        text(&b.handle(welcome), 23, 43);
        execute(&mut a, 43);
        execute(&mut b, 43);
        let mut out = Vec::new();
        assert!(b.decrypt(A, &protected(&mut a), &mut out) && out == OPUS);

        // Ya en el grupo, B puede procesar directamente el commit de A por op 29.
        const C: u64 = 303;
        let mut c = client(C, A);
        let package = binary(c.handle(sfu.sender()), 26);
        let proposals = sfu.add(1, &package);
        for member in [&mut a, &mut b] {
            member.handle(DaveEvent::ClientsConnect { user_ids: vec![C] });
        }
        let (commit, _) = split_reply(a.handle(append(proposals.clone())));
        binary(b.handle(append(proposals)), 28);
        for member in [&mut a, &mut b] {
            let actions = member.handle(DaveEvent::AnnounceCommit {
                transition_id: 44,
                commit: commit.clone(),
            });
            text(&actions, 23, 44);
            execute(member, 44);
        }
        assert!(b.decrypt(A, &protected(&mut a), &mut out) && out == OPUS);
    }

    #[test]
    fn proposals_without_group_recover() {
        let mut a = client(A, B);
        // Vector TLS vacío válido, recibido antes del emisor externo.
        recovery(a.handle(append(vec![0])), 0);
    }

    #[test]
    fn revoke_cancels_the_pending_commit() {
        let sfu = Sfu::new();
        let mut a = client(A, B);
        let mut b = client(B, A);
        binary(a.handle(sfu.sender()), 26);
        let package = binary(b.handle(sfu.sender()), 26);
        let (commit, _) = sfu.commit(&mut a, &package, 3);
        let reference = a
            .session
            .group()
            .unwrap()
            .pending_proposals()
            .next()
            .unwrap()
            .proposal_reference_ref()
            .tls_serialize_detached()
            .unwrap();
        let revoke = DaveEvent::Proposals {
            operation: ProposalOperation::Revoke,
            proposals: VLBytes::new(reference).tls_serialize_detached().unwrap(),
        };
        assert!(a.handle(revoke).is_empty());
        assert!(a.handle(commit).is_empty());
        execute(&mut a, 3);
        assert!(a.privacy_code().is_none());
    }

    #[test]
    fn malformed_mls_lengths_do_not_panic() {
        let sfu = Sfu::new();
        let mut a = client(A, B);
        let mut b = client(B, A);
        assert!(a.handle(DaveEvent::ExternalSender(vec![0xff])).is_empty());
        binary(a.handle(sfu.sender()), 26);
        let package = binary(b.handle(sfu.sender()), 26);
        for operation in [ProposalOperation::Append, ProposalOperation::Revoke] {
            let actions = a.handle(DaveEvent::Proposals {
                operation,
                proposals: vec![3, 0],
            });
            recovery(actions, 0);
        }
        let (mut event, _) = sfu.commit(&mut a, &package, 33);
        let DaveEvent::AnnounceCommit { commit, .. } = &mut event else {
            unreachable!()
        };
        commit.pop();
        recovery(a.handle(event), 33);
    }

    #[test]
    fn losing_the_pending_group_requests_reconnection() {
        let sfu = Sfu::new();
        let mut a = client(A, B);
        binary(a.handle(sfu.sender()), 26);
        let bad_sender = || DaveEvent::ExternalSender(vec![4, 1]);
        assert_eq!(a.handle(bad_sender()), [VoiceAction::Reconnect]);

        // Con el grupo ya establecido, davey rechaza el op 25 sin modificarlo.
        let (mut a, mut b) = sfu.active();
        assert!(a.handle(bad_sender()).is_empty());
        assert!(b.decrypt(A, &protected(&mut a), &mut Vec::new()));
    }

    #[test]
    fn transition_execute_switches_keys() {
        let sfu = Sfu::new();
        let (mut a, mut b) = sfu.prepare(FIRST);
        let mut clear = vec![1];
        assert!(!a.encrypt_opus(OPUS, &mut clear));
        assert!(clear.is_empty());
        execute(&mut a, FIRST);
        assert!(b.decrypt(A, &protected(&mut a), &mut clear));
        execute(&mut b, FIRST);
        let initial = b.privacy_code().unwrap();

        // B aún no tiene el Welcome del segundo grupo. Solo conoce la clave vieja.
        let in_flight = protected(&mut a);
        new_group(&mut a);
        let package = new_group(&mut b);
        let (commit, welcome) = sfu.commit(&mut a, &package, 7);
        text(&a.handle(commit), 23, 7);
        execute(&mut a, 8);
        assert!(a.privacy_code().as_ref() == Some(&initial));
        assert!(a.is_e2ee_active());
        assert!(b.decrypt(A, &protected(&mut a), &mut clear));
        execute(&mut a, 7);
        let fresh = protected(&mut a);
        assert!(!b.decrypt(A, &fresh, &mut clear));
        text(&b.handle(welcome), 23, 7);
        assert!(b.privacy_code().as_ref() == Some(&initial));
        assert!(b.decrypt(A, &fresh, &mut clear));
        assert!(b.decrypt(A, &in_flight, &mut clear));
        execute(&mut b, 7);
        assert!(b.privacy_code().unwrap() != initial);
        assert!(b.privacy_code() == a.privacy_code());
    }

    #[test]
    fn downgrade_is_terminal_even_with_a_pending_transition() {
        let (mut a, _) = Sfu::new().prepare(7);
        for transition_id in [0, 8] {
            let action = a.handle(DaveEvent::PrepareTransition {
                transition_id,
                protocol_version: 0,
            });
            if transition_id == 0 {
                assert_eq!(action, [VoiceAction::Fatal(VoiceFatal::DaveRequired)]);
            } else {
                assert!(action.is_empty());
            }
        }
        execute(&mut a, 7);
        assert!(!a.is_e2ee_active());
        assert!(!a.encrypt_opus(OPUS, &mut Vec::new()));
        assert!(a.privacy_code().is_none());
    }

    #[test]
    fn silence_frame_passthrough() {
        let (mut a, mut b) = Sfu::new().active();
        let mut out = vec![7; 5];
        let silence = &[0xf8, 0xff, 0xfe];
        assert!(a.encrypt_opus(silence, &mut out) && out == silence);
        assert!(b.decrypt(A, silence, &mut out) && out == silence);
        for frame in [&silence[..2], &[0xf8, 0xff, 0xfe, 0], &[]] {
            assert!(!b.decrypt(A, frame, &mut out));
            assert!(out.is_empty());
        }
    }

    #[test]
    fn no_secrets_in_debug() {
        let (a, b) = Sfu::new().active();
        let empty = E2ee::new(999, 888).unwrap();
        assert!(format!("{a:?}") == format!("{empty:?}"));
        assert!(format!("{b:#?}") == format!("{empty:#?}"));
    }

    #[test]
    fn speaking_and_roster_follow_gateway_membership() {
        let sfu = Sfu::new();
        let mut a = client(A, B);
        let mut b = client(B, A);
        assert_eq!(a.user_for_ssrc(2), None);
        a.on_speaking(B, 2);
        assert_eq!(a.user_for_ssrc(2), Some(B));
        a.on_speaking(B, 5);
        assert_eq!(a.user_for_ssrc(2), None);
        assert_eq!(a.user_for_ssrc(5), Some(B));
        a.on_client_disconnect(B);
        assert_eq!(a.user_for_ssrc(5), None);

        binary(a.handle(sfu.sender()), 26);
        let package = binary(b.handle(sfu.sender()), 26);
        recovery(a.handle(append(sfu.add(0, &package))), 0);
        a.handle(DaveEvent::ClientsConnect { user_ids: vec![B] });
        binary(a.handle(append(sfu.add(0, &package))), 28);
    }

    #[test]
    fn v0_description_cannot_be_repaired_in_place() {
        let mut b = client(B, A);
        assert_eq!(
            b.on_session_description(0),
            [VoiceAction::Fatal(VoiceFatal::DaveRequired)]
        );
        assert!(b.on_session_description(1).is_empty());
        assert!(b.handle(Sfu::new().sender()).is_empty());
        assert!(!b.decrypt(A, OPUS, &mut Vec::new()));
        assert!(!b.is_e2ee_active());
    }

    #[test]
    fn initial_versions_and_immediate_transition() {
        let sfu = Sfu::new();
        let mut a = client(A, B);
        let mut b = client(B, A);
        let mut out = Vec::new();
        binary(a.on_session_description(1), 26);
        assert!(a.handle(sfu.sender()).is_empty());
        let package = binary(b.on_session_description(1), 26);
        assert!(b.handle(sfu.sender()).is_empty());
        let (commit, welcome) = sfu.commit(&mut a, &package, 0);
        assert!(a.handle(commit).is_empty());
        assert!(b.handle(welcome).is_empty());
        assert!(
            a.handle(DaveEvent::PrepareEpoch {
                epoch: 2,
                protocol_version: 1
            })
            .is_empty()
        );
        assert!(b.decrypt(A, &protected(&mut a), &mut out));
        assert!(b.is_e2ee_active());
        assert!(!b.decrypt(A, OPUS, &mut out));
        assert!(!a.decrypt(B, OPUS, &mut out));
        for (protocol_version, reason) in [
            (0, VoiceFatal::DaveRequired),
            (2, VoiceFatal::UnsupportedDaveVersion),
        ] {
            let mut member = client(A, B);
            assert_eq!(
                member.handle(DaveEvent::PrepareEpoch {
                    epoch: 1,
                    protocol_version,
                }),
                [VoiceAction::Fatal(reason)]
            );
        }
        assert_eq!(
            a.handle(DaveEvent::PrepareTransition {
                transition_id: 4,
                protocol_version: 2
            }),
            [VoiceAction::Fatal(VoiceFatal::UnsupportedDaveVersion)]
        );
    }
}
