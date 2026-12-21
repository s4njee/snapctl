use anyhow::{Result, ensure};
use snapctl_capture::export::{self, Capabilities, Preset};
use std::process::Command;

#[test]
#[ignore = "requires FFmpeg and FFprobe with the desktop export encoders"]
fn destination_presets_decode_with_two_audio_tracks() -> Result<()> {
    let folder = tempfile::tempdir()?;
    let source = folder.path().join("source.mkv");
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
        .arg(&source)
        .status()?;
    ensure!(status.success(), "Could not generate the export fixture");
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
