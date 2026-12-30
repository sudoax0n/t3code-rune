//! The short sounds behind notifications and snapshots.

use std::cell::RefCell;
use std::thread::{self, JoinHandle};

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
        let length = clip.duration();
        // No sound device is an ordinary machine without speakers.
        if let Ok(player) = AudioClipPlayer::open(clip) {
            player.play();
            thread::sleep(length);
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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
