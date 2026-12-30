//! The short sounds behind notifications and snapshots.

use std::cell::RefCell;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rune_media_av::{AudioClip, AudioClipPlayer};
use t3_core::App;
use t3_prefs::client::SnapShotSound;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    Completion,
    Input,
    SnapShot(SnapShotSound),
}

impl Sound {
    fn bytes(self) -> &'static [u8] {
        match self {
            Self::Completion => include_bytes!("../assets/notification-completion.mp3"),
            Self::Input => include_bytes!("../assets/notification-input.mp3"),
            Self::SnapShot(SnapShotSound::SoftPop) => {
                include_bytes!("../assets/snap-shot-whoosh.mp3")
            }
            Self::SnapShot(SnapShotSound::CameraShutter) => {
                include_bytes!("../assets/snap-shot-click.mp3")
            }
        }
    }
}

/// The sounds that ring now, or are about to.
#[derive(Default)]
struct Sounds(RefCell<Vec<(Sound, JoinHandle<()>)>>);

pub(crate) fn register(app: &mut App) {
    app.insert(Sounds::default());
}

/// Plays a sound, unless the same one is still playing: ten threads finishing together ring once.
pub fn play(app: &App, sound: Sound) {
    if rune::is_headless() {
        return;
    }
    start(app, sound, move || {
        let Ok(clip) = AudioClip::decode(sound.bytes().to_vec()) else { return };
        // No sound device is an ordinary machine without speakers.
        if let Ok(player) = AudioClipPlayer::open(clip) {
            play_to_end(&player);
        }
    });
}

fn start(app: &App, sound: Sound, run: impl FnOnce() + Send + 'static) {
    let mut ringing = app.get::<Sounds>().0.borrow_mut();
    ringing.retain(|(_, worker)| !worker.is_finished());
    if ringing.iter().any(|(other, _)| *other == sound) {
        return;
    }
    // The device can take seconds to answer, and the window must not wait for it.
    if let Ok(worker) = thread::Builder::new().spawn(run) {
        ringing.push((sound, worker));
    }
}

fn play_to_end(player: &AudioClipPlayer) {
    // Dropping the player cuts off any audio still buffered by the device. Allow a slow
    // device time to drain, but never suppress the next notification indefinitely.
    let worker = thread::current();
    player.set_waker(Arc::new(move || worker.unpark()));
    let deadline = Instant::now() + player.clip().duration() + Duration::from_secs(3);
    player.play();
    while player.is_playing() {
        let Some(left) = deadline.checked_duration_since(Instant::now()) else { break };
        thread::park_timeout(left);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune_media_av::AudioOutputState;

    #[test]
    fn waits_for_the_device_to_finish_the_clip() {
        let clip = AudioClip::from_pcm_f32(48_000, 1, vec![0.0; 1200]).unwrap();
        let player = AudioClipPlayer::open_silent(clip).unwrap();
        // Make the device take longer than the decoded duration.
        player.set_rate(0.25);
        play_to_end(&player);
        assert_eq!(player.state(), AudioOutputState::Ended);
    }

    #[test]
    fn a_worker_panic_does_not_mute_later_sounds() {
        use std::sync::mpsc;
        let mut app = App::default();
        register(&mut app);
        let (release, gate) = mpsc::channel();
        start(&app, Sound::Input, move || {
            gate.recv().unwrap();
            panic!("simulated device panic");
        });
        let (sent, heard) = mpsc::channel();
        let ring = |name| {
            let sent = sent.clone();
            start(&app, Sound::Input, move || sent.send(name).unwrap());
        };
        for _ in 0..10 {
            ring("duplicate");
        }
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            ring("retry");
            if let Ok(sound) = heard.recv_timeout(Duration::from_millis(10)) {
                assert_eq!(sound, "retry");
                break;
            }
            assert!(Instant::now() < deadline, "no retry after panic");
        }
    }
}
