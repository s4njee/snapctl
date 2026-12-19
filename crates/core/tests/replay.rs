use snapctl_core::{Timeline, fixture};
use std::{fs::OpenOptions, time::Duration};

#[test]
fn repeated_pause_commands_preserve_the_first_boundary() {
    let mut time = Timeline::default();
    let ms = Duration::from_millis;
    time.pause(ms(100));
    time.pause(ms(120));
    assert_eq!(time.timestamp(ms(125)), None);
    time.resume(ms(150));
    time.resume(ms(160));
    assert_eq!(time.timestamp(ms(170)), Some(ms(120)));
    time.pause(ms(200));
    time.resume(ms(300));
    assert_eq!(time.timestamp(ms(310)), Some(ms(160)));
}

#[test]
fn replay_checks_order_clicks_timing_and_truncation() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("capture.mkv");
    fixture::generate(&path)?;
    fixture::verify(&path)?;
    let clip = OpenOptions::new().write(true).open(&path)?;
    clip.set_len(clip.metadata()?.len() / 2)?;
    assert!(fixture::verify(&path).is_err());
    Ok(())
}
