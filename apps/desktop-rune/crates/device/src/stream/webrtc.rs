//! The hub accepts one complete offer per viewer. Only signalling goes through the hub:
//! the peer sends H.264 over SRTP, directly or through the relay in its stream settings.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use rtc::rtcp::payload_feedbacks::picture_loss_indication::PictureLossIndication;
use rtc::rtp::codec::h264::H264Packet;
use rtc::rtp::packetizer::Depacketizer;
use rtc::rtp_transceiver::rtp_sender::{RTCRtpCodec, RTCRtpCodecParameters, RtpCodecKind};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::time::timeout;
use uuid::Uuid;
use webrtc::media_stream::track_remote::{TrackRemote, TrackRemoteEvent};
use webrtc::peer_connection::turn_tls::{TurnTlsConfig, TurnTlsTrust, rustls};
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCConfiguration, RTCConfigurationBuilder, RTCIceGatheringState, RTCIceServer,
    RTCIceTransportPolicy, RTCPeerConnectionState, RTCSdpType, RTCSessionDescription, Registry,
    SettingEngineBuilder, register_default_interceptors,
};
use webrtc::rtp_transceiver::{RTCRtpTransceiverDirection, RTCRtpTransceiverInit};

use super::{End, FIRST_FRAME, Shared, Video, Wire, protocol};

#[derive(Default)]
pub(super) struct Controls {
    pub active: AtomicBool,
    pub stop: Notify,
    pub keyframe: Notify,
    pub presented: Notify,
}

struct Handler {
    gathered: Notify,
    failed: Notify,
    video: mpsc::Sender<Arc<dyn TrackRemote>>,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Handler {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathered.notify_one();
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if matches!(state, RTCPeerConnectionState::Failed | RTCPeerConnectionState::Closed) {
            self.failed.notify_one();
        }
    }

    async fn on_track(&self, track: Arc<dyn TrackRemote>) {
        let _ = self.video.try_send(track);
    }
}

// Peer errors can include SDP, credentials or a URL. Never forward them to the UI or logs.
impl From<webrtc::error::Error> for End {
    fn from(_: webrtc::error::Error) -> Self {
        End::Retry(Some("Device stream connection failed.".into()))
    }
}

// The library's derived Debug includes the TURN password.
#[derive(Default)]
pub(super) struct Settings(RTCConfiguration);

impl std::fmt::Debug for Settings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WebRTC settings (redacted)")
    }
}

fn configuration(settings: &Value) -> Settings {
    let mut servers = Vec::new();
    for server in settings["iceServers"].as_array().into_iter().flatten() {
        let urls = match &server["urls"] {
            Value::String(url) => vec![url.clone()],
            Value::Array(urls) => urls.iter().filter_map(Value::as_str).map(String::from).collect(),
            _ => continue,
        };
        servers.push(RTCIceServer {
            urls,
            username: server["username"].as_str().unwrap_or_default().into(),
            credential: server["credential"].as_str().unwrap_or_default().into(),
        });
    }
    let policy = if settings["iceTransportPolicy"] == "relay" {
        RTCIceTransportPolicy::Relay
    } else {
        RTCIceTransportPolicy::All
    };
    Settings(
        RTCConfigurationBuilder::new()
            .with_ice_servers(servers)
            .with_ice_transport_policy(policy)
            .build(),
    )
}

async fn connect(
    config: RTCConfiguration,
    handler: Arc<Handler>,
) -> Result<impl PeerConnection, End> {
    let mut media = MediaEngine::default();
    for (payload_type, profile) in [(102, "42e01f"), (104, "42001f"), (106, "640032")] {
        media.register_codec(
            RTCRtpCodecParameters {
                payload_type,
                rtp_codec: RTCRtpCodec {
                    mime_type: "video/H264".into(),
                    clock_rate: 90_000,
                    sdp_fmtp_line: format!(
                        "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id={profile}"
                    ),
                    ..Default::default()
                },
            },
            RtpCodecKind::Video,
        )?;
    }
    let registry = register_default_interceptors(Registry::new(), &mut media)?;
    let roots = rustls::RootCertStore::from_iter(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let tls = TurnTlsConfig::new(TurnTlsTrust::Roots(Arc::new(roots)))
        .map_err(|_| End::Fail("Could not set up a secure video relay.".into()))?;
    let relay_only = config.ice_transport_policy() == RTCIceTransportPolicy::Relay;
    let peer = PeerConnectionBuilder::new()
        .with_configuration(config)
        .with_setting_engine(SettingEngineBuilder::new().with_turn_tls(tls).build())
        .with_media_engine(media)
        .with_interceptor_registry(registry)
        .with_handler(handler)
        .with_udp_addrs(vec!["0.0.0.0:0", "[::]:0"])
        .build()
        .await
        .map_err(|error| {
            if relay_only {
                End::Fail("Could not set up the device video relay.".into())
            } else {
                End::from(error)
            }
        })?;
    Ok(peer)
}

async fn gather(
    peer: &impl PeerConnection,
    gathered: &Notify,
) -> Result<RTCSessionDescription, End> {
    peer.add_transceiver_from_kind(
        RtpCodecKind::Video,
        Some(RTCRtpTransceiverInit {
            direction: RTCRtpTransceiverDirection::Recvonly,
            ..Default::default()
        }),
    )
    .await?;
    peer.set_local_description(peer.create_offer(None).await?).await?;
    // There is no trickle route. Allow slow relays time to gather, then use what we have.
    let _ = timeout(Duration::from_secs(4), gathered.notified()).await;
    let offer = peer
        .local_description()
        .await
        .ok_or_else(|| End::Retry(Some("Could not start the video connection.".into())))?;
    if !offer.sdp.lines().any(|line| line.starts_with("a=candidate:")) {
        return Err(End::Retry(Some("Device stream found no network candidates yet.".into())));
    }
    Ok(offer)
}

// These are finite JSON requests, so limit the whole exchange even on a slow trickle.
fn signalling_agent(limit: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(limit))
        .build()
        .into()
}

impl Shared {
    pub(super) fn webrtc_settings(&self) -> Option<Settings> {
        let agent = signalling_agent(Duration::from_secs(5));
        if !self.halt.guard(&agent) {
            return None;
        }
        let api = self.hub.get_json(&agent, "/api?device={device}")?;
        let settings =
            if api["streamSettings"].is_null() { &api["stream"] } else { &api["streamSettings"] };
        (settings["transport"] == "webrtc").then(|| configuration(settings))
    }

    fn signal_path(&self, action: &str) -> String {
        match self.hub.wire {
            Wire::Sim => format!("/helper/{{device}}/webrtc/{action}"),
            Wire::Emu => format!("/webrtc/{action}?device={{device}}"),
        }
    }

    fn exchange(
        &self,
        id: &str,
        offer: RTCSessionDescription,
    ) -> Result<RTCSessionDescription, End> {
        let agent = signalling_agent(FIRST_FRAME);
        if !self.halt.guard(&agent) {
            return Err(End::Stopped);
        }
        let body = json!({"type":"offer", "codec":"h264", "sdp":offer.sdp, "sessionId":id});
        let mut response = self
            .hub
            .post(&agent, &self.signal_path("offer"), Some(&body))
            .map_err(|_| End::Retry(Some("Could not reach the device.".into())))?;
        match response.status().as_u16() {
            200..=299 => {}
            401 | 403 => return Err(End::Unauthorized),
            status => {
                return Err(End::Retry(Some(format!("Device stream offer failed ({status})."))));
            }
        }
        response
            .body_mut()
            .read_json::<RTCSessionDescription>()
            .ok()
            .filter(|answer| answer.sdp_type == RTCSdpType::Answer)
            .ok_or_else(|| End::Retry(Some("Device stream returned an invalid answer.".into())))
    }

    pub(super) fn webrtc(&self, Settings(config): Settings) {
        self.peer.active.store(true, Ordering::Relaxed);
        while !self.halt.stopped() {
            let Err(end) = self.session(config.clone()) else { return };
            if !self.settle(end, |detail| self.reconnecting(detail)) {
                break;
            }
        }
    }

    fn session(&self, config: RTCConfiguration) -> Result<(), End> {
        // Keep the ICE driver running while this worker makes the blocking signed HTTP request.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .map_err(|_| End::Fail("Could not start the device video worker.".into()))?;
        let (video, mut tracks) = mpsc::channel(1);
        let handler = Arc::new(Handler { gathered: Notify::new(), failed: Notify::new(), video });
        let peer = runtime.block_on(connect(config, handler.clone()))?;
        let id = Uuid::new_v4().to_string();
        let mut offered = false;
        let play = async {
            let offer = gather(&peer, &handler.gathered).await?;
            offered = true;
            let answer = self.exchange(&id, offer)?;
            peer.set_remote_description(answer).await.map_err(|_| {
                End::Retry(Some("Device stream returned an invalid answer.".into()))
            })?;
            self.push(Video::Restart(None));
            if let Some(track) = tracks.recv().await {
                self.receive(track).await?;
            }
            Err(End::Retry(Some("Device stream ended.".into())))
        };
        let stalled =
            async { while timeout(FIRST_FRAME, self.peer.presented.notified()).await.is_ok() {} };
        let result = runtime.block_on(async {
            tokio::select! {
                _ = self.peer.stop.notified() => Ok(()),
                _ = handler.failed.notified() => Err(End::Retry(Some("Device stream connection failed.".into()))),
                _ = stalled => Err(End::Retry(Some("Device stream stalled.".into()))),
                end = play => end,
            }
        });
        let _ = runtime.block_on(peer.close());
        drop(runtime);
        if offered {
            // Release the capture even if the panel closed while the offer was in flight.
            let agent = signalling_agent(Duration::from_secs(2));
            let _ =
                self.hub.post(&agent, &self.signal_path("close"), Some(&json!({"sessionId": id})));
        }
        result
    }

    async fn receive(&self, track: Arc<dyn TrackRemote>) -> Result<(), End> {
        let mut h264 = H264Packet::default();
        let mut frame = Vec::new();
        let mut next = None;
        let mut timestamp = None;
        let mut last_request = None;
        let mut needs_key = true;
        let Some(&media_ssrc) = track.ssrcs().await.first() else { return Ok(()) };
        while !self.halt.stopped() {
            let event = tokio::select! {
                _ = self.peer.keyframe.notified() => {
                    track.write_rtcp(vec![Box::new(PictureLossIndication {
                        sender_ssrc: 0,
                        media_ssrc,
                    })]).await?;
                    last_request = Some(Instant::now());
                    continue;
                }
                event = track.poll() => event,
            };
            let Some(event) = event else { break };
            let packet = match event {
                TrackRemoteEvent::OnRtpPacket(packet) => packet,
                TrackRemoteEvent::OnEnded | TrackRemoteEvent::OnError => break,
                _ => continue,
            };
            let header = packet.header;
            // Never join fragments across a missing packet. Ask for a fresh keyframe
            // instead of feeding dependent frames to a decoder with stale references.
            if let Some(expected) = next {
                let offset = header.sequence_number.wrapping_sub(expected) as i16;
                if offset < 0 {
                    continue;
                }
                if offset > 0 || timestamp.is_some_and(|previous| previous != header.timestamp) {
                    h264 = H264Packet::default();
                    frame.clear();
                    needs_key = true;
                }
            }
            next = Some(header.sequence_number.wrapping_add(1));
            if packet.payload.is_empty() {
                continue;
            }
            timestamp = (!header.marker).then_some(header.timestamp);
            let Ok(nals) = h264.depacketize(&packet.payload) else {
                h264 = H264Packet::default();
                frame.clear();
                needs_key = true;
                continue;
            };
            frame.extend_from_slice(&nals);
            if frame.len() > 64 << 20 || self.behind() {
                return Err(End::Retry(Some("Video decoder fell behind.".into())));
            }
            if !header.marker || frame.is_empty() {
                continue;
            }
            let data = std::mem::take(&mut frame);
            let key = protocol::nals(&data).any(|nal| nal.first().is_some_and(|b| b & 31 == 5));
            if key {
                needs_key = false;
            }
            if !needs_key {
                self.push(Video::Frame { key, data });
            } else if last_request
                .is_none_or(|at: Instant| at.elapsed() >= Duration::from_millis(500))
            {
                self.peer.keyframe.notify_one();
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_relay_only_host_never_falls_back_to_direct_candidates() {
        let config = configuration(&json!({
            "iceTransportPolicy": "relay",
            "iceServers": [
                {"urls": "stun:example.org"},
                {"urls": ["turn:example.org", "turns:example.org?transport=tcp"], "username": "viewer", "credential":"test"}
            ]
        }));
        assert_eq!(format!("{config:?}"), "WebRTC settings (redacted)");
        let Settings(config) = config;
        assert_eq!(config.ice_transport_policy(), RTCIceTransportPolicy::Relay);
        let servers = config.ice_servers();
        assert_eq!(servers[0].urls, ["stun:example.org"]);
        assert_eq!(servers[1].urls.len(), 2);
        assert!(servers[1].urls().is_ok());
    }
}
