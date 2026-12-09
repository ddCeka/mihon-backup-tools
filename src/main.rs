use anyhow::{anyhow, bail, Context, Result};
use jiff::{civil::Date, tz::TimeZone, Timestamp, ToSpan, ZonedDateTime};
use clap::{Parser, Subcommand};
use flate2::{read::GzDecoder, Compression, GzBuilder};
use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use terminal_size::{terminal_size, Width};

#[derive(Parser)]
#[command(
    name = "mihon-tool",
    about = "Unpack, edit, and repack .tachibk backups"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    Unpack {
        backup_file: PathBuf,
        #[arg(short, long)]
        date: Option<String>,
    },
    Repack {
        proto_file: PathBuf,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        skip_check: bool,
    },
    Compile {
        json_file: PathBuf,
        #[arg(short, long)]
        proto: Option<PathBuf>,
        #[arg(short, long)]
        output: Option<PathBuf>,
        #[arg(long)]
        pack: bool,
        #[arg(long = "remove-title")]
        remove_title: Vec<String>,
        #[arg(long = "remove-source")]
        remove_source: Vec<i64>,
        #[arg(long, value_parser = ["url", "name", "num_date"])]
        dedup: Option<String>,
        #[arg(long)]
        dry_run: bool,
    },
}

fn get_term_width() -> usize {
    terminal_size()
        .map(|(Width(w), _)| (w as usize).min(60))
        .unwrap_or(48)
}

fn short_end(text: &str, max_len: usize) -> String {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return "-".to_string();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_len {
        trimmed.to_string()
    } else {
        let take = max_len.saturating_sub(3);
        let prefix: String = chars.into_iter().take(take).collect();
        format!("{prefix}...")
    }
}

fn short_start(text: &str, max_len: usize) -> String {
    let trimmed = text.trim();
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= max_len {
        trimmed.to_string()
    } else {
        let take = max_len.saturating_sub(3);
        let suffix: String = chars
            .into_iter()
            .rev()
            .take(take)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();
        format!("...{suffix}")
    }
}

fn ms_to_local(ms: i64) -> Option<ZonedDateTime> {
    if ms == 0 {
        None
    } else {
        Timestamp::from_millisecond(ms)
            .ok()
            .map(|ts| ts.to_zoned_datetime(TimeZone::system()))
    }
}

fn ms_to_iso(ms: i64) -> Option<String> {
    ms_to_local(ms).map(|zdt| zdt.strftime("%Y-%m-%dT%H:%M:%S%.f%:z").to_string())
}

fn ms_to_short_dt(ms: i64) -> String {
    ms_to_local(ms)
        .map(|zdt| zdt.strftime("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_else(|| "-".to_string())
}

fn ms_to_date(ms: i64) -> Option<String> {
    ms_to_local(ms).map(|zdt| zdt.strftime("%Y-%m-%d").to_string())
}

fn write_reproducible_gzip(path: &Path, data: &[u8]) -> Result<()> {
    let f_out = File::create(path)?;
    let mut gz = GzBuilder::new()
        .filename("")
        .mtime(0)
        .write(f_out, Compression::default());
    gz.write_all(data)?;
    gz.finish()?;
    Ok(())
}

#[derive(Clone, Debug)]
enum ProtoVal {
    Varint(u64),
    Fixed64([u8; 8]),
    Bytes(Vec<u8>),
    Fixed32([u8; 4]),
}

#[derive(Clone, Debug)]
struct ProtoRecord {
    field_num: u32,
    wire_type: u8,
    val: ProtoVal,
}

fn read_varint(buf: &[u8], pos: &mut usize) -> Result<u64> {
    let mut val: u64 = 0;
    let mut shift: u32 = 0;
    loop {
        if *pos >= buf.len() {
            bail!("Unexpected EOF while reading varint");
        }
        let b = buf[*pos];
        *pos += 1;
        val |= ((b & 0x7F) as u64) << shift;
        if (b & 0x80) == 0 {
            return Ok(val);
        }
        shift += 7;
        if shift >= 64 {
            bail!("Varint overflow at byte {}", *pos);
        }
    }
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

fn parse_proto_ordered(buf: &[u8]) -> Result<Vec<ProtoRecord>> {
    let mut records = Vec::new();
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_varint(buf, &mut pos)?;
        let field_num = (tag >> 3) as u32;
        let wire_type = (tag & 0x07) as u8;

        if field_num == 0 {
            bail!("Invalid field number 0 at byte {pos}");
        }

        let val = match wire_type {
            0 => ProtoVal::Varint(read_varint(buf, &mut pos)?),
            1 => {
                if pos + 8 > buf.len() {
                    bail!("Truncated 64-bit field");
                }
                let mut arr = [0u8; 8];
                arr.copy_from_slice(&buf[pos..pos + 8]);
                pos += 8;
                ProtoVal::Fixed64(arr)
            }
            2 => {
                let len = read_varint(buf, &mut pos)? as usize;
                if pos + len > buf.len() {
                    bail!("Truncated field #{field_num} (need {len}B)");
                }
                let slice = buf[pos..pos + len].to_vec();
                pos += len;
                ProtoVal::Bytes(slice)
            }
            5 => {
                if pos + 4 > buf.len() {
                    bail!("Truncated 32-bit field");
                }
                let mut arr = [0u8; 4];
                arr.copy_from_slice(&buf[pos..pos + 4]);
                pos += 4;
                ProtoVal::Fixed32(arr)
            }
            _ => bail!("Unsupported wire type {wire_type} at byte {pos}"),
        };

        records.push(ProtoRecord {
            field_num,
            wire_type,
            val,
        });
    }
    Ok(records)
}

fn serialize_proto(records: &[ProtoRecord]) -> Vec<u8> {
    let mut out = Vec::new();
    for rec in records {
        let tag = ((rec.field_num as u64) << 3) | (rec.wire_type as u64);
        encode_varint(tag, &mut out);
        match &rec.val {
            ProtoVal::Varint(v) => encode_varint(*v, &mut out),
            ProtoVal::Fixed64(b) => out.extend_from_slice(b),
            ProtoVal::Fixed32(b) => out.extend_from_slice(b),
            ProtoVal::Bytes(b) => {
                encode_varint(b.len() as u64, &mut out);
                out.extend_from_slice(b);
            }
        }
    }
    out
}

fn set_field(
    records: Vec<ProtoRecord>,
    target: u32,
    wire_type: u8,
    new_val: ProtoVal,
) -> Vec<ProtoRecord> {
    let mut updated = false;
    let mut out = Vec::with_capacity(records.len() + 1);
    for rec in records {
        if rec.field_num == target && !updated {
            out.push(ProtoRecord {
                field_num: target,
                wire_type,
                val: new_val.clone(),
            });
            updated = true;
        } else if rec.field_num != target {
            out.push(rec);
        }
    }
    if !updated {
        out.push(ProtoRecord {
            field_num: target,
            wire_type,
            val: new_val,
        });
    }
    out
}

fn get_varint(records: &[ProtoRecord], field: u32) -> Option<u64> {
    records
        .iter()
        .find_map(|r| match (&r.val, r.field_num == field) {
            (ProtoVal::Varint(v), true) => Some(*v),
            _ => None,
        })
}

fn get_string(records: &[ProtoRecord], field: u32) -> String {
    records
        .iter()
        .find_map(|r| match (&r.val, r.field_num == field) {
            (ProtoVal::Bytes(b), true) => Some(String::from_utf8_lossy(b).into_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

fn get_f32(records: &[ProtoRecord], field: u32) -> f32 {
    records
        .iter()
        .find_map(|r| match (&r.val, r.field_num == field) {
            (ProtoVal::Fixed32(b), true) => Some(f32::from_le_bytes(*b)),
            _ => None,
        })
        .unwrap_or(0.0)
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct ChapterJson {
    name: String,
    chapter_number: f64,
    scanlator: String,
    url: String,
    date_fetch_ms: i64,
    date_fetch_date: Option<String>,
    date_fetch_short: String,
    date_fetch_iso: Option<String>,
    date_upload_ms: i64,
    date_upload_short: String,
    date_upload_iso: Option<String>,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct MangaJson {
    backup_index: usize,
    source_id: Option<i64>,
    title: String,
    url: String,
    chapter_count: usize,
    chapters: Vec<ChapterJson>,
}

fn parse_target_window(date_str: &str) -> Result<Option<(String, i64, i64)>> {
    let trimmed = date_str.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    let date = Date::strptime("%Y-%m-%d", trimmed)
        .map_err(|_| anyhow!("Invalid date. Use YYYY-MM-DD"))?;
    let local_zdt = date
        .at(0, 0, 0, 0)
        .to_zoned_datetime(TimeZone::system())
        .map_err(|_| anyhow!("Ambiguous or invalid local time"))?;

    let start_ms = local_zdt
        .checked_sub(1.days())?
        .timestamp()
        .as_millisecond();
    let end_ms = local_zdt
        .checked_add(2.days())?
        .timestamp()
        .as_millisecond();

    Ok(Some((date.to_string(), start_ms, end_ms)))
}

fn detect_duplicates(chapters: &[ChapterJson]) -> Vec<(String, String, Vec<ChapterJson>)> {
    let mut by_url: HashMap<&str, Vec<&ChapterJson>> = HashMap::new();
    let mut by_name_scan: HashMap<(&str, &str), Vec<&ChapterJson>> = HashMap::new();
    let mut by_num_date: HashMap<(i64, &str), Vec<&ChapterJson>> = HashMap::new();

    for ch in chapters {
        if !ch.url.is_empty() {
            by_url.entry(&ch.url).or_default().push(ch);
        }
        by_name_scan
            .entry((&ch.name, &ch.scanlator))
            .or_default()
            .push(ch);

        if ch.chapter_number >= 0.0 {
            if let Some(ref f_date) = ch.date_fetch_date {
                let num_bits = (ch.chapter_number * 1000.0).round() as i64;
                by_num_date
                    .entry((num_bits, f_date.as_str()))
                    .or_default()
                    .push(ch);
            }
        }
    }

    let mut issues = Vec::new();

    for (url, items) in by_url {
        if items.len() > 1 {
            issues.push((
                "Dup URL".to_string(),
                short_end(url, 32),
                items.into_iter().cloned().collect(),
            ));
        }
    }

    for ((name, scanlator), items) in by_name_scan {
        if items.len() > 1 {
            issues.push((
                "Dup Name+Group".to_string(),
                format!("{} [{}]", short_end(name, 22), short_end(scanlator, 12)),
                items.into_iter().cloned().collect(),
            ));
        }
    }

    for ((num_millis, fetch_date), items) in by_num_date {
        if items.len() > 1 {
            let unique_urls: HashSet<&str> = items.iter().map(|c| c.url.as_str()).collect();
            if unique_urls.len() > 1 {
                let num = (num_millis as f64) / 1000.0;
                issues.push((
                    "Same Ch# & Date".to_string(),
                    format!("Ch.{num} ({fetch_date})"),
                    items.into_iter().cloned().collect(),
                ));
            }
        }
    }

    issues
}

fn cmd_unpack(backup_file: &Path, date_opt: Option<String>) -> Result<()> {
    let w = get_term_width();
    let line = "-".repeat(w);

    let date_input = match date_opt {
        Some(d) => d,
        None => {
            print!("Filter date (YYYY-MM-DD, Enter=skip): ");
            io::stdout().flush()?;
            let mut buf = String::new();
            io::stdin().read_line(&mut buf)?;
            buf.trim().to_string()
        }
    };

    let target_window = parse_target_window(&date_input)?;

    let f = File::open(backup_file).context("Failed to open backup file")?;
    let mut decoder = GzDecoder::new(f);
    let mut raw_data = Vec::new();
    decoder
        .read_to_end(&mut raw_data)
        .context("Failed to decompress gzip")?;

    let mut proto_out = backup_file.as_os_str().to_os_string();
    proto_out.push(".proto");
    let proto_out = PathBuf::from(proto_out);
    fs::write(&proto_out, &raw_data)?;

    let root = parse_proto_ordered(&raw_data)?;
    let manga_entries: Vec<&[u8]> = root
        .iter()
        .filter_map(|r| match (&r.val, r.field_num == 1) {
            (ProtoVal::Bytes(b), true) => Some(b.as_slice()),
            _ => None,
        })
        .collect();

    let mut parsed_library = Vec::new();
    let mut date_matches = Vec::new();
    let mut duplicate_reports = Vec::new();

    for (idx_zero, manga_bytes) in manga_entries.iter().enumerate() {
        let idx = idx_zero + 1;
        let m_fields = parse_proto_ordered(manga_bytes)?;
        let source_id = get_varint(&m_fields, 1).map(|v| v as i64);
        let url = get_string(&m_fields, 2);
        let title = get_string(&m_fields, 3);

        let mut chapters = Vec::new();
        for rec in &m_fields {
            if rec.field_num == 16 {
                if let ProtoVal::Bytes(ch_bytes) = &rec.val {
                    let c_fields = parse_proto_ordered(ch_bytes)?;
                    let ch_url = get_string(&c_fields, 1);
                    let ch_name = get_string(&c_fields, 2);
                    let scanlator = get_string(&c_fields, 3);
                    let date_fetch = get_varint(&c_fields, 7).unwrap_or(0) as i64;
                    let date_upload = get_varint(&c_fields, 8).unwrap_or(0) as i64;
                    let raw_f32 = get_f32(&c_fields, 9);
                    let ch_num = ((raw_f32 as f64) * 1000.0).round() / 1000.0;

                    let ch_info = ChapterJson {
                        name: ch_name,
                        chapter_number: ch_num,
                        scanlator,
                        url: ch_url,
                        date_fetch_ms: date_fetch,
                        date_fetch_date: ms_to_date(date_fetch),
                        date_fetch_short: ms_to_short_dt(date_fetch),
                        date_fetch_iso: ms_to_iso(date_fetch),
                        date_upload_ms: date_upload,
                        date_upload_short: ms_to_short_dt(date_upload),
                        date_upload_iso: ms_to_iso(date_upload),
                    };

                    if let Some((_, start_ms, end_ms)) = &target_window {
                        if (*start_ms <= date_fetch && date_fetch <= *end_ms)
                            || (*start_ms <= date_upload && date_upload <= *end_ms)
                        {
                            date_matches.push((idx, title.clone(), ch_info.clone()));
                        }
                    }

                    chapters.push(ch_info);
                }
            }
        }

        let dup_issues = detect_duplicates(&chapters);
        if !dup_issues.is_empty() {
            let has_target_date = if let Some((ref t_str, _, _)) = target_window {
                dup_issues.iter().any(|(_, _, ch_list)| {
                    ch_list
                        .iter()
                        .any(|c| c.date_fetch_date.as_deref() == Some(t_str.as_str()))
                })
            } else {
                false
            };

            duplicate_reports.push((idx, title.clone(), has_target_date, dup_issues));
        }

        parsed_library.push(MangaJson {
            backup_index: idx,
            source_id,
            title,
            url,
            chapter_count: chapters.len(),
            chapters,
        });
    }

    let mut json_out = backup_file.as_os_str().to_os_string();
    json_out.push(".json");
    let json_out = PathBuf::from(json_out);
    let json_text = serde_json::to_string_pretty(&parsed_library)?;
    fs::write(&json_out, json_text)?;

    println!("\n{line}");
    println!(
        "Entries: {} | Duplicates: {}",
        manga_entries.len(),
        duplicate_reports.len()
    );
    println!(
        "Proto : {}",
        short_end(&proto_out.to_string_lossy(), w.saturating_sub(9))
    );
    println!(
        "JSON  : {}",
        short_end(&json_out.to_string_lossy(), w.saturating_sub(9))
    );
    println!("{line}");

    println!("[1] DUPLICATE CHAPTERS");
    if target_window.is_some() {
        duplicate_reports.sort_by_key(|r| !r.2);
    }

    if duplicate_reports.is_empty() {
        println!("  None found.");
    } else {
        for (b_idx, title, matches_date, issues) in &duplicate_reports {
            let star = if *matches_date { " *MATCH*" } else { "" };
            println!(
                "\n#{b_idx} {}{star}",
                short_end(title, w.saturating_sub(12))
            );
            for (reason, detail, ch_list) in issues {
                println!("  ! {reason}: {detail}");
                for c in ch_list {
                    println!("    - {} | {}", short_end(&c.name, 22), c.date_fetch_short);
                    println!("      {}", short_end(&c.url, w.saturating_sub(7)));
                }
            }
        }
    }

    if let Some((target_date_str, _, _)) = target_window {
        println!("\n{line}");
        println!("[2] AROUND {target_date_str}");
        if date_matches.is_empty() {
            println!("  None found.");
        } else {
            for (idx, title, ch) in &date_matches {
                println!("\n#{idx} {}", short_end(title, w.saturating_sub(6)));
                println!("  {} (#{})", short_end(&ch.name, 22), ch.chapter_number);
                println!("  F:{} | U:{}", ch.date_fetch_short, ch.date_upload_short);
            }
        }
    }

    println!("\n{line}");
    Ok(())
}

fn cmd_repack(proto_file: &Path, output: Option<PathBuf>, skip_check: bool) -> Result<()> {
    let w = get_term_width();
    let line = "-".repeat(w);

    if !proto_file.is_file() {
        bail!("[!] File not found: {}", proto_file.display());
    }

    let raw_data = fs::read(proto_file)?;
    if raw_data.is_empty() {
        bail!("[!] Input .proto file is empty.");
    }

    let mut manga_count = None;
    if !skip_check {
        match parse_proto_ordered(&raw_data) {
            Ok(records) => {
                let count = records
                    .iter()
                    .filter(|r| r.field_num == 1 && r.wire_type == 2)
                    .count();
                manga_count = Some(count);
            }
            Err(e) => {
                println!("\n{line}");
                println!("[!] PROTO VALIDATION FAILED");
                println!("    {e}");
                println!("    Aborting so you don't restore a corrupt backup.");
                println!("{line}\n");
                std::process::exit(1);
            }
        }
    }

    let out_path = match output {
        Some(p) => p,
        None => {
            let s = proto_file.to_string_lossy();
            let base = s
                .strip_suffix(".tachibk.proto")
                .or_else(|| s.strip_suffix(".proto"))
                .unwrap_or(&s);
            PathBuf::from(format!("{base}_repacked.tachibk"))
        }
    };

    write_reproducible_gzip(&out_path, &raw_data)?;

    let raw_kb = (raw_data.len() as f64) / 1024.0;
    let gz_kb = (fs::metadata(&out_path)?.len() as f64) / 1024.0;

    println!("\n{line}");
    println!(" REPACK COMPLETE");
    if let Some(count) = manga_count {
        println!(" Entries : {count} manga verified");
    }
    println!(" Size    : {raw_kb:.1} KB -> {gz_kb:.1} KB");
    println!(
        " Output  : {}",
        short_start(&out_path.to_string_lossy(), w.saturating_sub(11))
    );
    println!("{line}\n");

    Ok(())
}

fn patch_chapter(orig_ch_bytes: Option<&[u8]>, ch_json: &ChapterJson) -> Result<Vec<u8>> {
    let mut recs = match orig_ch_bytes {
        Some(b) => parse_proto_ordered(b)?,
        None => Vec::new(),
    };

    recs = set_field(recs, 1, 2, ProtoVal::Bytes(ch_json.url.as_bytes().to_vec()));
    recs = set_field(
        recs,
        2,
        2,
        ProtoVal::Bytes(ch_json.name.as_bytes().to_vec()),
    );

    if !ch_json.scanlator.is_empty() {
        recs = set_field(
            recs,
            3,
            2,
            ProtoVal::Bytes(ch_json.scanlator.as_bytes().to_vec()),
        );
    } else {
        recs.retain(|r| r.field_num != 3);
    }

    recs = set_field(recs, 7, 0, ProtoVal::Varint(ch_json.date_fetch_ms as u64));
    recs = set_field(recs, 8, 0, ProtoVal::Varint(ch_json.date_upload_ms as u64));

    let packed_float = (ch_json.chapter_number as f32).to_le_bytes();
    recs = set_field(recs, 9, 5, ProtoVal::Fixed32(packed_float));

    Ok(serialize_proto(&recs))
}

fn patch_manga(
    orig_manga_bytes: Option<&[u8]>,
    m_json: &MangaJson,
    dedup_mode: Option<&str>,
) -> Result<(Vec<u8>, usize)> {
    let mut recs = match orig_manga_bytes {
        Some(b) => parse_proto_ordered(b)?,
        None => Vec::new(),
    };

    if let Some(src_id) = m_json.source_id {
        recs = set_field(recs, 1, 0, ProtoVal::Varint(src_id as u64));
    }
    recs = set_field(recs, 2, 2, ProtoVal::Bytes(m_json.url.as_bytes().to_vec()));
    recs = set_field(
        recs,
        3,
        2,
        ProtoVal::Bytes(m_json.title.as_bytes().to_vec()),
    );

    let orig_chapters: Vec<Vec<u8>> = recs
        .iter()
        .filter_map(|r| match (&r.val, r.field_num == 16 && r.wire_type == 2) {
            (ProtoVal::Bytes(b), true) => Some(b.clone()),
            _ => None,
        })
        .collect();

    let mut orig_by_url = HashMap::new();
    for ch_b in &orig_chapters {
        let c_recs = parse_proto_ordered(ch_b)?;
        let url = get_string(&c_recs, 1);
        if !url.is_empty() {
            orig_by_url.insert(url, ch_b.as_slice());
        }
    }

    let mut seen_keys = HashSet::new();
    let mut rebuilt_chapters = Vec::new();
    let mut removed_dups = 0;

    for (idx, ch_j) in m_json.chapters.iter().enumerate() {
        let key: Option<String> = match dedup_mode {
            Some("url") => Some(ch_j.url.clone()),
            Some("name") => Some(format!("{}\0{}", ch_j.name, ch_j.scanlator)),
            Some("num_date") => Some(format!(
                "{}\0{}",
                (ch_j.chapter_number * 1000.0).round() as i64,
                ch_j.date_fetch_date.as_deref().unwrap_or("")
            )),
            _ => None,
        };

        if let Some(k) = key {
            if !seen_keys.insert(k) {
                removed_dups += 1;
                continue;
            }
        }

        let mut base_bytes = orig_by_url.get(&ch_j.url).copied();
        if base_bytes.is_none()
            && m_json.chapters.len() == orig_chapters.len()
            && idx < orig_chapters.len()
        {
            base_bytes = Some(orig_chapters[idx].as_slice());
        }

        let patched_ch = patch_chapter(base_bytes, ch_j)?;
        rebuilt_chapters.push(ProtoRecord {
            field_num: 16,
            wire_type: 2,
            val: ProtoVal::Bytes(patched_ch),
        });
    }

    let mut final_recs = Vec::new();
    let mut inserted = false;
    for rec in recs {
        if rec.field_num == 16 {
            if !inserted {
                final_recs.extend(rebuilt_chapters.clone());
                inserted = true;
            }
        } else {
            final_recs.push(rec);
        }
    }
    if !inserted {
        final_recs.extend(rebuilt_chapters);
    }

    Ok((serialize_proto(&final_recs), removed_dups))
}

#[allow(clippy::too_many_arguments)]
fn cmd_compile(
    json_file: &Path,
    proto: Option<PathBuf>,
    output: Option<PathBuf>,
    pack: bool,
    remove_title: Vec<String>,
    remove_source: Vec<i64>,
    dedup: Option<String>,
    dry_run: bool,
) -> Result<()> {
    let w = get_term_width();
    let line = "-".repeat(w);

    let proto_in = match proto {
        Some(p) => p,
        None => {
            let s = json_file.to_string_lossy();
            if let Some(stripped) = s.strip_suffix(".json") {
                PathBuf::from(format!("{stripped}.proto"))
            } else {
                bail!("[!] Base .proto file not found. Pass it with -p <file.proto>");
            }
        }
    };

    if !proto_in.is_file() {
        bail!("[!] Base .proto file not found: {}", proto_in.display());
    }

    let json_str = fs::read_to_string(json_file)?;
    let edited_library: Vec<MangaJson> = serde_json::from_str(&json_str)?;

    let root_bytes = fs::read(&proto_in)?;
    let root_recs = parse_proto_ordered(&root_bytes)?;

    let orig_manga_list: Vec<Vec<u8>> = root_recs
        .iter()
        .filter_map(|r| match (&r.val, r.field_num == 1 && r.wire_type == 2) {
            (ProtoVal::Bytes(b), true) => Some(b.clone()),
            _ => None,
        })
        .collect();

    let other_root_recs: Vec<ProtoRecord> =
        root_recs.into_iter().filter(|r| r.field_num != 1).collect();

    let title_patterns: Vec<Regex> = remove_title
        .iter()
        .map(|pat| RegexBuilder::new(pat).case_insensitive(true).build())
        .collect::<std::result::Result<_, _>>()?;

    let source_blacklist: HashSet<i64> = remove_source.into_iter().collect();

    let mut kept_manga_recs = Vec::new();
    let mut removed_manga = 0;
    let mut total_dups_removed = 0;
    let mut total_chapters = 0;

    for entry in &edited_library {
        let blocked_src = entry
            .source_id
            .map_or(false, |id| source_blacklist.contains(&id));
        let blocked_title = title_patterns.iter().any(|p| p.is_match(&entry.title));

        if blocked_src || blocked_title {
            removed_manga += 1;
            continue;
        }

        let orig_blob = if entry.backup_index >= 1 && entry.backup_index <= orig_manga_list.len() {
            Some(orig_manga_list[entry.backup_index - 1].as_slice())
        } else {
            None
        };

        let (patched_blob, dups_dropped) = patch_manga(orig_blob, entry, dedup.as_deref())?;
        total_dups_removed += dups_dropped;
        total_chapters += entry.chapters.len().saturating_sub(dups_dropped);

        kept_manga_recs.push(ProtoRecord {
            field_num: 1,
            wire_type: 2,
            val: ProtoVal::Bytes(patched_blob),
        });
    }

    let mut final_root_recs = kept_manga_recs;
    let kept_count = final_root_recs.len();
    final_root_recs.extend(other_root_recs);
    let final_bytes = serialize_proto(&final_root_recs);

    let s = json_file.to_string_lossy();
    let base = s
        .strip_suffix(".tachibk.json")
        .or_else(|| s.strip_suffix(".json"))
        .unwrap_or(&s);

    let proto_out = output.unwrap_or_else(|| PathBuf::from(format!("{base}_edited.proto")));
    let tachibk_out = PathBuf::from(format!("{base}_edited.tachibk"));

    println!("{line}\n");
    println!(
        " JSON -> PROTO COMPILER{}",
        if dry_run { " [DRY RUN]" } else { "" }
    );
    println!("{line}");
    println!(" Manga   : {kept_count} kept, {removed_manga} removed");
    println!(" Chapters: {total_chapters} kept, {total_dups_removed} dups dropped");

    if !dry_run {
        fs::write(&proto_out, &final_bytes)?;
        println!(
            " Proto   : {}",
            short_start(&proto_out.to_string_lossy(), w.saturating_sub(11))
        );

        if pack {
            write_reproducible_gzip(&tachibk_out, &final_bytes)?;
            println!(
                " Backup  : {}",
                short_start(&tachibk_out.to_string_lossy(), w.saturating_sub(11))
            );
        }
    }

    println!("{line}\n");
    Ok(())
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Commands::Unpack { backup_file, date } => cmd_unpack(&backup_file, date),
        Commands::Repack {
            proto_file,
            output,
            skip_check,
        } => cmd_repack(&proto_file, output, skip_check),
        Commands::Compile {
            json_file,
            proto,
            output,
            pack,
            remove_title,
            remove_source,
            dedup,
            dry_run,
        } => cmd_compile(
            &json_file,
            proto,
            output,
            pack,
            remove_title,
            remove_source,
            dedup,
            dry_run,
        ),
    }
}
