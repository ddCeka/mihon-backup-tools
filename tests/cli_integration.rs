use flate2::{Compression, write::GzEncoder};
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::PathBuf;
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

fn create_temp_dir(prefix: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!("mihon_tool_{prefix}_{nanos}"));
    fs::create_dir_all(&dir).expect("failed to create temp dir");
    dir
}

fn encode_varint(mut val: u64, out: &mut Vec<u8>) {
    loop {
        let b = (val & 0x7F) as u8;
        val >>= 7;
        if val != 0 {
            out.push(b | 0x80);
        } else {
            out.push(b);
            break;
        }
    }
}

fn push_varint_field(field_num: u32, val: u64, out: &mut Vec<u8>) {
    encode_varint((field_num as u64) << 3, out);
    encode_varint(val, out);
}

fn push_bytes_field(field_num: u32, bytes: &[u8], out: &mut Vec<u8>) {
    encode_varint(((field_num as u64) << 3) | 2, out);
    encode_varint(bytes.len() as u64, out);
    out.extend_from_slice(bytes);
}

fn push_f32_field(field_num: u32, val: f32, out: &mut Vec<u8>) {
    encode_varint(((field_num as u64) << 3) | 5, out);
    out.extend_from_slice(&val.to_le_bytes());
}

fn write_sample_backup(path: &PathBuf) {
    // 2026-06-15T12:30:45.123Z -> UTC: 2026-06-15 12:30 | Asia/Jakarta (+07:00): 2026-06-15 19:30
    let ts_match_ms: u64 = 1781526645123;
    // 2026-01-10T00:00:00.000Z -> UTC: 2026-01-10 00:00 | Asia/Jakarta (+07:00): 2026-01-10 07:00
    let ts_other_ms: u64 = 1768003200000;

    let mut ch1 = Vec::new();
    push_bytes_field(1, b"/manga/test/ch-1", &mut ch1);
    push_bytes_field(2, b"Chapter 1", &mut ch1);
    push_bytes_field(3, b"ScanGroupA", &mut ch1);
    push_varint_field(7, ts_match_ms, &mut ch1); // date_fetch
    push_varint_field(8, ts_match_ms, &mut ch1); // date_upload
    push_f32_field(9, 1.0, &mut ch1);

    let mut ch2_dup = Vec::new();
    push_bytes_field(1, b"/manga/test/ch-1", &mut ch2_dup);
    push_bytes_field(2, b"Chapter 1 (Dup)", &mut ch2_dup);
    push_bytes_field(3, b"ScanGroupA", &mut ch2_dup);
    push_varint_field(7, ts_other_ms, &mut ch2_dup);
    push_varint_field(8, ts_other_ms, &mut ch2_dup);
    push_f32_field(9, 1.0, &mut ch2_dup);

    let mut ch3 = Vec::new();
    push_bytes_field(1, b"/manga/test/ch-2", &mut ch3);
    push_bytes_field(2, b"Chapter 2", &mut ch3);
    push_varint_field(7, 0, &mut ch3);
    push_varint_field(8, 0, &mut ch3);
    push_f32_field(9, 2.0, &mut ch3);

    let mut manga = Vec::new();
    push_varint_field(1, 123456789, &mut manga); // source_id
    push_bytes_field(2, b"/manga/test", &mut manga); // url
    push_bytes_field(3, b"Test Manga Title", &mut manga); // title
    push_bytes_field(16, &ch1, &mut manga);
    push_bytes_field(16, &ch2_dup, &mut manga);
    push_bytes_field(16, &ch3, &mut manga);

    let mut root = Vec::new();
    push_bytes_field(1, &manga, &mut root);

    let file = File::create(path).expect("failed to create .tachibk");
    let mut gz = GzEncoder::new(file, Compression::default());
    gz.write_all(&root).expect("failed to write gzip data");
    gz.finish().expect("failed to finish gzip");
}

#[test]
fn test_unpack_deterministic_tz_and_window_filter() {
    let dir = create_temp_dir("unpack");
    let backup_path = dir.join("sample.tachibk");
    write_sample_backup(&backup_path);

    let bin = env!("CARGO_BIN_EXE_mihon-tool");

    // Set TZ=Asia/Jakarta for Unix runners; Windows/minimal runners without tzdb fall back to system/UTC.
    let output = Command::new(bin)
        .env("TZ", "Asia/Jakarta")
        .args([
            "unpack",
            backup_path.to_str().unwrap(),
            "--date",
            "2026-06-15",
        ])
        .output()
        .expect("failed to execute binary");

    assert!(
        output.status.success(),
        "unpack failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let json_path = dir.join("sample.tachibk.json");
    let json_raw = fs::read_to_string(&json_path).expect("missing .json output");
    let parsed: Value = serde_json::from_str(&json_raw).expect("invalid JSON");

    let chapters = parsed[0]["chapters"].as_array().unwrap();
    assert_eq!(chapters.len(), 3);

    let ch1 = &chapters[0];
    let ch1_iso = ch1["date_fetch_iso"].as_str().unwrap();
    let ch1_short = ch1["date_fetch_short"].as_str().unwrap();
    let ch1_upload_short = ch1["date_upload_short"].as_str().unwrap();

    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("Entries: 1 | Duplicates: 1"));
    assert!(stdout.contains("[2] AROUND 2026-06-15"));
    assert!(stdout.contains("Chapter 1 (#1)"));
    assert!(
        stdout.contains(&format!("F:{ch1_short} | U:{ch1_upload_short}")),
        "stdout did not contain expected formatted timestamp line: F:{ch1_short} | U:{ch1_upload_short}\nstdout:\n{stdout}"
    );

    // Check exact timestamp formatting depending on whether TZ=Asia/Jakarta or UTC was resolved
    if ch1_iso.ends_with("+07:00") {
        assert_eq!(ch1_iso, "2026-06-15T19:30:45.123+07:00");
        assert_eq!(ch1["date_fetch_date"].as_str().unwrap(), "2026-06-15");
        assert_eq!(ch1_short, "2026-06-15 19:30");

        let ch2 = &chapters[1];
        assert_eq!(
            ch2["date_fetch_iso"].as_str().unwrap(),
            "2026-01-10T07:00:00+07:00"
        );
        assert_eq!(ch2["date_fetch_date"].as_str().unwrap(), "2026-01-10");
        assert_eq!(
            ch2["date_fetch_short"].as_str().unwrap(),
            "2026-01-10 07:00"
        );
    } else if ch1_iso.ends_with("+00:00") || ch1_iso.ends_with('Z') {
        assert!(
            ch1_iso.starts_with("2026-06-15T12:30:45.123"),
            "unexpected UTC ISO: {ch1_iso}"
        );
        assert_eq!(ch1["date_fetch_date"].as_str().unwrap(), "2026-06-15");
        assert_eq!(ch1_short, "2026-06-15 12:30");

        let ch2 = &chapters[1];
        let ch2_iso = ch2["date_fetch_iso"].as_str().unwrap();
        assert!(
            ch2_iso.starts_with("2026-01-10T00:00:00"),
            "unexpected UTC ISO: {ch2_iso}"
        );
        assert_eq!(ch2["date_fetch_date"].as_str().unwrap(), "2026-01-10");
        assert_eq!(
            ch2["date_fetch_short"].as_str().unwrap(),
            "2026-01-10 00:00"
        );
    } else {
        // Any other runner local timezone: ensure short and date fields are consistent with ISO
        assert_eq!(&ch1_iso[..10], ch1["date_fetch_date"].as_str().unwrap());
        assert_eq!(
            format!("{} {}", &ch1_iso[..10], &ch1_iso[11..16]),
            ch1_short
        );
    }

    let ch3 = &chapters[2];
    assert!(ch3["date_fetch_date"].is_null());
    assert!(ch3["date_fetch_iso"].is_null());
    assert_eq!(ch3["date_fetch_short"].as_str().unwrap(), "-");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn test_compile_dedup_and_repack_roundtrip() {
    let dir = create_temp_dir("roundtrip");
    let backup_path = dir.join("sample.tachibk");
    write_sample_backup(&backup_path);

    let bin = env!("CARGO_BIN_EXE_mihon-tool");

    let unpack = Command::new(bin)
        .env("TZ", "Asia/Jakarta")
        .args(["unpack", backup_path.to_str().unwrap(), "--date", ""])
        .output()
        .unwrap();
    assert!(unpack.status.success());

    let json_path = dir.join("sample.tachibk.json");
    let edited_proto_path = dir.join("sample_edited.proto");

    let compile = Command::new(bin)
        .env("TZ", "Asia/Jakarta")
        .args([
            "compile",
            json_path.to_str().unwrap(),
            "--dedup",
            "url",
            "--pack",
        ])
        .output()
        .unwrap();
    assert!(
        compile.status.success(),
        "compile failed: {}",
        String::from_utf8_lossy(&compile.stderr)
    );

    let compile_stdout = String::from_utf8_lossy(&compile.stdout);
    assert!(compile_stdout.contains("Manga   : 1 kept, 0 removed"));
    assert!(compile_stdout.contains("Chapters: 2 kept, 1 dups dropped"));
    assert!(edited_proto_path.is_file());
    assert!(dir.join("sample_edited.tachibk").is_file());

    let repacked_path = dir.join("final.tachibk");
    let repack = Command::new(bin)
        .env("TZ", "Asia/Jakarta")
        .args([
            "repack",
            edited_proto_path.to_str().unwrap(),
            "--output",
            repacked_path.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    assert!(repack.status.success());

    let repack_stdout = String::from_utf8_lossy(&repack.stdout);
    assert!(repack_stdout.contains("Entries : 1 manga verified"));
    assert!(repacked_path.is_file());

    let _ = fs::remove_dir_all(&dir);
}
