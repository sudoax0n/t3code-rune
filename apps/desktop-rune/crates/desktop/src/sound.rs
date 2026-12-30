//! The short sounds behind notifications and snapshots.

use std::sync::{Arc, Mutex, PoisonError};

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
struct Sounds(Arc<Mutex<Vec<Sound>>>);

pub(crate) fn register(app: &mut App) {
    app.insert(Sounds::default());
}

/// Plays a sound, unless the same one is still playing: ten threads finishing together ring once.
pub fn play(app: &App, sound: Sound) {
    if rune::is_headless() {
        return;
    }
    let ringing = Arc::clone(&app.get::<Sounds>().0);
    {
        let mut ringing = ringing.lock().unwrap_or_else(PoisonError::into_inner);
        if ringing.contains(&sound) {
            return;
        }
        ringing.push(sound);
    }
    // The device can take seconds to answer, and the window must not wait for it.
    std::thread::spawn(move || {
        ring(sound);
        ringing.lock().unwrap_or_else(PoisonError::into_inner).retain(|it| *it != sound);
    });
}

/// Returns once the sound has ended, since dropping its player stops it.
fn ring(sound: Sound) {
    let Ok(clip) = AudioClip::decode(sound.bytes().to_vec()) else { return };
    let length = clip.duration();
    // No sound device is an ordinary machine without speakers.
    if let Ok(player) = AudioClipPlayer::open(clip) {
        player.play();
        std::thread::sleep(length);
    }
}
