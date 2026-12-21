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

#[test]
#[ignore = "requires FFmpeg and FFprobe with GIF palette filters"]
fn gif_decodes_twenty_distinct_frames_and_writes_repeats() -> Result<()> {
    use export::animation::{Dither, Gif, Repeat, render_gif};
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.mkv");
    let gif = directory.path().join("animation.gif");
    fixture(&source)?;
    render_gif(
        &source,
        &gif,
        Edits {
            end: Some(2.0),
            width: Some(320),
            fps: Some(10),
            ..Default::default()
        },
        Gif {
            dither: Dither::Bayer,
            repeat: Repeat::Additional(2),
        },
        &Capabilities::discover()?,
        &Control::default(),
    )?;
    let media = export::inspect(&gif)?;
    assert_eq!((media.width, media.height), (320, 180));
    assert!((media.duration - 2.0).abs() <= 0.01, "{}", media.duration);
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-ignore_loop", "1", "-i"])
        .arg(&gif)
        .args(["-map", "0:v:0", "-f", "framehash", "-"])
        .output()?;
    ensure!(out.status.success(), "Decode the GIF sequence");
    let decoded = String::from_utf8(out.stdout)?;
    let frames: Vec<_> = decoded
        .lines()
        .filter(|line| !line.starts_with('#'))
        .filter_map(|line| line.rsplit(',').next())
        .collect();
    assert_eq!(frames.len(), 20);
    assert_eq!(
        frames
            .iter()
            .collect::<std::collections::HashSet<_>>()
            .len(),
        20
    );
    let bytes = std::fs::read(&gif)?;
    assert!(
        bytes
            .windows(16)
            .any(|bytes| bytes == b"NETSCAPE2.0\x03\x01\x02\x00\x00")
    );
    Ok(())
}

#[test]
#[ignore = "requires FFmpeg and FFprobe with libaom and the AVIF muxer"]
fn avif_sequence_has_twenty_decodable_frames_and_a_multi_frame_preview() -> Result<()> {
    use export::animation::{Avif, Repeat, preview_avif, render_avif};
    let directory = tempfile::tempdir()?;
    let source = directory.path().join("source.mkv");
    let output = directory.path().join("animation.avif");
    fixture(&source)?;
    let caps = Capabilities::discover()?;
    let edits = Edits {
        end: Some(2.0),
        width: Some(320),
        fps: Some(10),
        ..Default::default()
    };
    let options = Avif {
        quality: 75,
        speed: 8,
        repeat: Repeat::Additional(2),
    };
    render_avif(&source, &output, edits, options, &caps, &Control::default())?;
    let decoded = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-count_frames",
            "-show_entries",
            "stream=codec_type,width,height,nb_read_frames:format=duration",
            "-of",
            "compact",
        ])
        .arg(&output)
        .output()?;
    ensure!(decoded.status.success(), "Decode the AVIF sequence");
    let details = String::from_utf8(decoded.stdout)?;
    assert!(
        details.contains("codec_type=video|width=320|height=180|nb_read_frames=20"),
        "{details}"
    );
    assert!(details.contains("duration=2.000000"), "{details}");
    assert!(!details.contains("codec_type=audio"));
    let preview = preview_avif(&source, edits, options, &caps)?;
    assert_eq!(preview.frames.len(), 8);
    assert_eq!(preview.fps, 10);
    assert!(
        preview
            .frames
            .iter()
            .all(|frame| frame.starts_with(b"\x89PNG\r\n\x1a\n"))
    );
    assert_ne!(preview.frames[0], preview.frames[7]);

    if let Ok(independent) = Command::new("avifdec").arg("--info").arg(&output).output() {
        ensure!(independent.status.success(), "Decode with libavif");
        let info = String::from_utf8(independent.stdout)?;
        assert!(
            info.contains("2.00 seconds") && info.contains("20 frames"),
            "{info}"
        );
        assert!(
            info.lines()
                .any(|line| line.contains("Repeat Count") && line.ends_with(": 2")),
            "{info}"
        );
        assert_eq!(
            info.lines()
                .filter(|line| line.contains("[duration 0.10"))
                .count(),
            20
        );
    }
    Ok(())
}
