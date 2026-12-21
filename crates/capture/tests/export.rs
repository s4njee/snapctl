use anyhow::{Result, ensure};
use snapctl_capture::export::{self, Capabilities, Control, Crop, Edits, Preset, Quality};
use std::process::Command;

fn fixture(source: &std::path::Path) -> Result<()> {
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin",
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x180:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=880:sample_rate=48000",
            "-map",
            "0:v",
            "-map",
            "1:a",
            "-map",
            "2:a",
            "-t",
            "2",
            "-c:v",
            "ffv1",
            "-c:a",
            "pcm_s16le",
        ])
        .arg(source)
        .status()?;
    ensure!(status.success(), "Could not generate the export fixture");
    Ok(())
}

#[test]
#[ignore = "requires FFmpeg and FFprobe with the desktop export encoders"]
fn destination_presets_decode_with_two_audio_tracks() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let source = folder.path().join("source.mkv");
    fixture(&source)?;
    let capabilities = Capabilities::discover()?;
    for (index, (preset, video, audio, pixel_format)) in [
        (Preset::Compatible, "h264", "aac", "yuv420p"),
        (Preset::Hevc, "hevc", "aac", "yuv420p"),
        (Preset::Hevc10, "hevc", "aac", "yuv420p10le"),
        (Preset::Vp9Web, "vp9", "opus", "yuv420p"),
        (Preset::Av1Web, "av1", "opus", "yuv420p"),
        (Preset::Av1Web10, "av1", "opus", "yuv420p10le"),
        (Preset::Av1Mp4, "av1", "aac", "yuv420p"),
        (Preset::ProRes, "prores", "pcm_s24le", "yuv422p10le"),
        (Preset::Lossless, "ffv1", "flac", "yuv420p"),
    ]
    .into_iter()
    .enumerate()
    {
        let output = folder
            .path()
            .join(format!("clip-{index}.{}", preset.extension()));
        export::transcode(&source, &output, preset, &capabilities)?;
        let result = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-count_frames",
                "-show_entries",
                "stream=codec_name,pix_fmt,nb_read_frames",
                "-of",
                "csv=p=0",
            ])
            .arg(&output)
            .output()?;
        let lines = String::from_utf8(result.stdout)?;
        assert!(result.status.success(), "{preset:?}");
        assert!(
            lines
                .lines()
                .any(|line| line == format!("{video},{pixel_format},20")),
            "{preset:?}: {lines}"
        );
        assert_eq!(
            lines
                .lines()
                .filter(|line| line.starts_with(&format!("{audio},")))
                .count(),
            2
        );
        assert!(export::transcode(&source, &output, preset, &capabilities).is_err());
        println!("{preset:?} decoded 20 frames and 2 {audio} tracks");
    }
    assert!(source.is_file());
    Ok(())
}

#[test]
#[ignore = "requires FFmpeg and FFprobe"]
fn cut_crop_resize_mute_and_copy_preserve_the_master() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let source = folder.path().join("source.mkv");
    fixture(&source)?;
    let master = std::fs::read(&source)?;
    let caps = Capabilities::discover()?;
    let edited = folder.path().join("edited.mp4");
    export::render(
        &source,
        &edited,
        Preset::Compatible,
        Edits {
            start: 0.5,
            end: Some(1.5),
            crop: Some(Crop {
                x: 20,
                y: 30,
                width: 220,
                height: 132,
            }),
            width: Some(160),
            fps: Some(5),
            quality: Quality::High,
            remove_audio: true,
            ..Default::default()
        },
        &caps,
        &Control::default(),
    )?;
    let media = export::inspect(&edited)?;
    assert_eq!((media.width, media.height), (160, 96));
    assert!((media.duration - 1.).abs() <= 0.01, "{}", media.duration);
    let copied = folder.path().join("copied.mp4");
    export::render(
        &edited,
        &copied,
        Preset::Compatible,
        Edits {
            stream_copy: true,
            ..Default::default()
        },
        &caps,
        &Control::default(),
    )?;
    let packets = |path| -> Result<String> {
        let out = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-show_entries",
                "packet=data_hash",
                "-show_data_hash",
                "md5",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()?;
        ensure!(out.status.success(), "Verify export packets");
        Ok(String::from_utf8(out.stdout)?)
    };
    let reference = packets(&edited)?;
    assert_eq!(reference.lines().count(), 5);
    assert_eq!(reference, packets(&copied)?);
    let bad = folder.path().join("bad.mp4");
    assert!(
        export::render(
            &edited,
            &bad,
            Preset::Compatible,
            Edits {
                start: 0.2,
                stream_copy: true,
                ..Default::default()
            },
            &caps,
            &Control::default()
        )
        .is_err()
    );
    assert!(!bad.exists());
    let cancelled = Control::default();
    cancelled.cancel();
    assert!(
        export::render(
            &source,
            &bad,
            Preset::Compatible,
            Edits::default(),
            &caps,
            &cancelled
        )
        .unwrap_err()
        .is::<export::Cancelled>()
    );
    assert!(!bad.exists());
    assert_eq!(std::fs::read(&source)?, master);
    Ok(())
}
