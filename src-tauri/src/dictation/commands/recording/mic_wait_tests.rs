use super::microphone::silence_for_permission;
use super::MicWait;
use crate::app::overlay::MicSilence;
use std::time::{Duration, Instant};

const MS: fn(u64) -> Duration = Duration::from_millis;

#[test]
fn a_mic_that_sends_sound_at_once_never_says_connecting() {
    let opened = Instant::now();
    let mut mic = MicWait::new(opened);
    let never = || -> Option<MicSilence> { panic!("nothing to explain") };
    assert_eq!(mic.update(true, opened + MS(30), never), None);
    assert_eq!(
        mic.update(false, opened + MS(9000), never),
        None,
        "later silence is just silence"
    );
}

#[test]
fn a_silent_mic_says_connecting_until_its_first_sound() {
    let opened = Instant::now();
    let mut mic = MicWait::new(opened);
    let connecting = Some(Some(MicSilence::Connecting));
    assert_eq!(
        mic.update(false, opened + MS(100), || None),
        None,
        "a short gap shows nothing"
    );
    assert_eq!(mic.update(false, opened + MS(300), || None), connecting);
    assert_eq!(mic.update(false, opened + MS(600), || None), None, "said once");
    assert_eq!(mic.update(true, opened + MS(1100), || None), Some(None));
    assert!(mic.shown.is_none());
    assert_eq!(mic.update(false, opened + MS(9000), || None), None);
}

#[test]
fn a_mic_that_stays_silent_does_not_say_connecting_for_ever() {
    let opened = Instant::now();
    let mut mic = MicWait::new(opened);
    mic.update(false, opened + MS(300), || None);
    assert_eq!(mic.update(false, opened + MS(4900), || None), None);
    assert_eq!(
        mic.update(false, opened + MS(5000), || None),
        Some(Some(MicSilence::NoSound))
    );
    assert_eq!(mic.update(false, opened + MS(9000), || None), None, "said once");
    assert_eq!(
        mic.update(true, opened + MS(9500), || None),
        Some(None),
        "it can still start"
    );
}

#[test]
fn a_silence_macos_causes_says_so_at_once_and_keeps_saying_it() {
    for why in [MicSilence::Reopen, MicSilence::NotAllowed, MicSilence::Asking] {
        let opened = Instant::now();
        let mut mic = MicWait::new(opened);
        assert_eq!(mic.update(false, opened + MS(300), || Some(why)), Some(Some(why)));
        assert_eq!(mic.update(false, opened + MS(9000), || None), None);
    }
}

#[test]
fn a_missing_permission_is_told_apart_from_a_quiet_mic() {
    assert_eq!(silence_for_permission("undetermined"), Some(MicSilence::Asking));
    assert_eq!(silence_for_permission("denied"), Some(MicSilence::NotAllowed));
    assert_eq!(silence_for_permission("restricted"), Some(MicSilence::NotAllowed));
    assert_eq!(silence_for_permission("granted"), None);
    assert_eq!(silence_for_permission("error"), None);
}
