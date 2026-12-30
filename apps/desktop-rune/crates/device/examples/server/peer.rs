//! Answer the panel's signed offer and send the example film over a real WebRTC track.
use std::io::Read;
use std::net::TcpStream;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rtc::media::Sample;
use rtc::media_stream::MediaStreamTrack;
use rtc::rtp_transceiver::rtp_sender::{
    RTCRtpCodec, RTCRtpCodecParameters, RTCRtpCodingParameters, RTCRtpEncodingParameters,
    RtpCodecKind,
};
use serde_json::Value;
use tokio::sync::Notify;
use tokio::time::{sleep, timeout};
use uuid::Uuid;
use webrtc::media_stream::track_local::static_sample::TrackLocalStaticSample;
use webrtc::peer_connection::{
    MediaEngine, PeerConnection, PeerConnectionBuilder, PeerConnectionEventHandler,
    RTCIceGatheringState, RTCPeerConnectionState, RTCSdpType, RTCSessionDescription,
};

use super::{Fake, Film, respond};

#[derive(Default)]
struct Viewer {
    gathered: Notify,
    connected: Notify,
}

#[async_trait::async_trait]
impl PeerConnectionEventHandler for Viewer {
    async fn on_ice_gathering_state_change(&self, state: RTCIceGatheringState) {
        if state == RTCIceGatheringState::Complete {
            self.gathered.notify_one();
        }
    }

    async fn on_connection_state_change(&self, state: RTCPeerConnectionState) {
        if state == RTCPeerConnectionState::Connected {
            self.connected.notify_one();
        }
    }
}

impl Fake {
    pub(super) fn signal(&self, stream: &mut TcpStream, request: &str, path: &str) {
        self.hear(path);
        let (head, _) = request.split_once("\r\n\r\n").unwrap();
        assert!(head.starts_with("POST "));
        let headers = head.to_ascii_lowercase();
        assert!(headers.contains("content-type: application/json"));
        let length: usize = headers
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .unwrap()
            .parse()
            .unwrap();
        let mut raw = vec![0; head.len() + 4 + length];
        stream.read_exact(&mut raw).unwrap();
        if self.webrtc.lock().unwrap().is_none() {
            return respond(stream, 403, "application/json", b"{}");
        }
        let body: Value = serde_json::from_slice(&raw[head.len() + 4..]).unwrap();
        let id = Uuid::parse_str(body["sessionId"].as_str().unwrap()).unwrap();
        assert_eq!(id.get_version_num(), 4);
        if path.contains("/close?") {
            assert!(self.session.lock().unwrap().take() == Some(id));
            self.hear("released viewer");
            return respond(stream, 200, "application/json", b"{}");
        }
        assert_eq!(body["codec"], "h264");
        *self.session.lock().unwrap() = Some(id);
        if self.state.lock().unwrap()["badAnswer"] == true {
            return respond(
                stream,
                200,
                "application/json",
                br#"{"type":"answer","sdp":"invalid private description"}"#,
            );
        }
        let offer: RTCSessionDescription = serde_json::from_value(body).unwrap();
        assert_eq!(offer.sdp_type, RTCSdpType::Offer);
        assert!(offer.sdp.contains("a=recvonly") && offer.sdp.contains("a=candidate:"));
        if self.webrtc.lock().unwrap().as_ref().unwrap()["iceTransportPolicy"] == "relay" {
            assert!(
                offer
                    .sdp
                    .lines()
                    .filter(|line| line.starts_with("a=candidate:"))
                    .all(|line| line.contains(" typ relay"))
            );
        }
        let height = if path.contains("serve-emu") { 800 } else { 780 };
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(self.send_video(stream, id, offer, height));
    }

    async fn send_video(
        &self,
        stream: &mut TcpStream,
        id: Uuid,
        offer: RTCSessionDescription,
        height: usize,
    ) {
        let handler = Arc::new(Viewer::default());
        let mut media = MediaEngine::default();
        let codec = RTCRtpCodec {
            mime_type: "video/H264".into(),
            clock_rate: 90_000,
            sdp_fmtp_line: "level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f"
                .into(),
            ..Default::default()
        };
        media
            .register_codec(
                RTCRtpCodecParameters { rtp_codec: codec.clone(), payload_type: 102 },
                RtpCodecKind::Video,
            )
            .unwrap();
        let peer = PeerConnectionBuilder::new()
            .with_media_engine(media)
            .with_handler(handler.clone())
            .with_udp_addrs(vec!["127.0.0.1:0"])
            .build()
            .await
            .unwrap();
        let track = Arc::new(
            TrackLocalStaticSample::new(
                Instant::now(),
                MediaStreamTrack::new(
                    "device".into(),
                    "screen".into(),
                    "film".into(),
                    RtpCodecKind::Video,
                    vec![RTCRtpEncodingParameters {
                        rtp_coding_parameters: RTCRtpCodingParameters {
                            ssrc: Some(1234),
                            ..Default::default()
                        },
                        codec,
                        ..Default::default()
                    }],
                ),
            )
            .unwrap(),
        );
        let sender = peer.add_track(track.clone()).await.unwrap();
        peer.set_remote_description(offer).await.unwrap();
        peer.set_local_description(peer.create_answer(None).await.unwrap()).await.unwrap();
        timeout(Duration::from_secs(3), handler.gathered.notified()).await.unwrap();
        let answer = peer.local_description().await.unwrap();
        respond(stream, 200, "application/json", &serde_json::to_vec(&answer).unwrap());
        if timeout(Duration::from_secs(8), handler.connected.notified()).await.is_ok() {
            let payload =
                sender.get_parameters().await.unwrap().rtp_parameters.codecs[0].payload_type;
            let mut film = Film::new(360, height);
            let duration = Duration::from_millis(33);
            for n in 0..self.frames {
                if *self.session.lock().unwrap() != Some(id) {
                    break;
                }
                let (_, data) = film.frame(n);
                let sample = Sample { data: data.into(), duration, ..Sample::new(Instant::now()) };
                if track.sample_writer(1234, payload).write_sample(&sample).await.is_err() {
                    break;
                }
                sleep(duration).await;
            }
            // Like an idle simulator, keep the peer alive until the matching close request.
            while *self.session.lock().unwrap() == Some(id) {
                sleep(duration).await;
            }
        }
        let _ = peer.close().await;
    }
}
