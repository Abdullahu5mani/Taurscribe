use super::MicWait;
use std::time::{Duration, Instant};

#[test]
fn a_mic_that_sends_sound_at_once_never_says_connecting() {
    let opened = Instant::now();
    let mut mic = MicWait::new(opened);
    assert_eq!(mic.update(true, opened + Duration::from_millis(30)), None);
    assert_eq!(
        mic.update(false, opened + Duration::from_secs(2)),
        None,
        "later silence is just silence"
    );
}

#[test]
fn a_silent_mic_says_connecting_until_its_first_sound() {
    let opened = Instant::now();
    let mut mic = MicWait::new(opened);
    assert_eq!(
        mic.update(false, opened + Duration::from_millis(100)),
        None,
        "a short gap shows nothing"
    );
    assert_eq!(mic.update(false, opened + Duration::from_millis(300)), Some(true));
    assert_eq!(
        mic.update(false, opened + Duration::from_millis(600)),
        None,
        "said once"
    );
    assert_eq!(mic.update(true, opened + Duration::from_millis(1100)), Some(false));
    assert!(!mic.shown);
    assert_eq!(mic.update(false, opened + Duration::from_secs(3)), None);
}
