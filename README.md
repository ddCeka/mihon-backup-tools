# mihon-tool

A lightweight, fast CLI toolkit written in Rust for inspecting, deduplicating, editing, and repacking Mihon / Tachiyomi (`.tachibk`) backup files.

It converts binary protobuf backups into human-readable JSON for inspection or bulk editing, and safely patches changes back into the original protobuf structure, preserving unknown fields, read states, categories, and metadata without data loss.

## Features

- **Lossless Unpacking:** Extracts `.tachibk` gzip archives into a raw `.proto` file alongside a structured `.json` representation of your library and chapters.
- **Duplicate Chapter Detection:** Automatically flags duplicate chapters by URL, exact name + scanlator group, or matching chapter number + fetch date.
- **Date Filtering:** Inspect chapters fetched or uploaded within a target date window (`YYYY-MM-DD`).
- **Non-Destructive Compilation:** Patches JSON edits (titles, URLs, chapter metadata, deletions) directly onto the base `.proto` records so unmapped fields remain intact.
- **Bulk Filtering & Deduplication:** Remove entries by regex title patterns, blacklist specific `source_id`s, and automatically drop duplicate chapters during compilation.
- **Safe Repacking:** Validates protobuf wire integrity before compressing back into reproducible `.tachibk` gzip archives.

## Installation

### Prerequisites
- Rust toolchain supporting **Edition 2024** (`rustc 1.85+`)

### Build from Source

```bash
git clone https://github.com/ddCeka/mihon-tool.git
cd mihon-tool
cargo build --release
```

The compiled binary will be located at `target/release/mihon-tool`.

## Usage

`mihon-tool` provides three core subcommands: `unpack`, `compile`, and `repack`.

### 1. Unpack a Backup
Decompresses a `.tachibk` file into `.tachibk.proto` and `.tachibk.json`, scans for duplicate chapters, and optionally filters activity around a specific date.

```bash
mihon-tool unpack backup.tachibk
```

**Options:**
- `-d, --date <YYYY-MM-DD>`: Filter and highlight chapters fetched/uploaded around a specific date (skips the interactive prompt).

### 2. Compile JSON Edits
Applies modifications from an edited `.json` file back onto the original `.proto` file.

```bash
mihon-tool compile backup.tachibk.json --pack
```

**Options:**
- `-p, --proto <FILE>`: Path to the base `.proto` file (defaults to matching the `.json` filename).
- `-o, --output <FILE>`: Custom output path for the compiled `.proto` file.
- `--pack`: Automatically compress the compiled `.proto` directly into an `_edited.tachibk` archive.
- `--remove-title <REGEX>`: Remove manga matching a case-insensitive regex pattern (can be used multiple times).
- `--remove-source <ID>`: Remove all manga belonging to a specific numeric `source_id` (can be used multiple times).
- `--dedup <MODE>`: Automatically remove duplicate chapters per manga. Supported modes:
  - `url`: Deduplicate by identical chapter URL.
  - `name`: Deduplicate by identical chapter name and scanlator.
  - `num_date`: Deduplicate by identical chapter number and fetch date.
- `--dry-run`: Preview how many manga and chapters will be kept or dropped without writing files.

### 3. Repack a Proto File
Validates a `.proto` file and compresses it into a `.tachibk` backup ready to be restored in Mihon or Tachiyomi.

```bash
mihon-tool repack backup.tachibk.proto
```

**Options:**
- `-o, --output <FILE>`: Custom output path for the `.tachibk` file.
- `--skip-check`: Bypass protobuf wire-format validation before repacking.

## Typical Workflow

1. **Unpack** your backup to inspect issues and generate editable files:
   ```bash
   mihon-tool unpack my_backup.tachibk --date 2025-05-01
   ```
2. **Edit** `my_backup.tachibk.json` in your preferred text editor (or leave it untouched if you only want to use CLI filters).
3. **Compile and pack** the cleaned backup with deduplication and filtering:
   ```bash
   mihon-tool compile my_backup.tachibk.json --dedup url --remove-title "Test Manga" --pack
   ```
4. **Restore** `my_backup_edited.tachibk` inside Mihon / Tachiyomi.

## Alternative tools

> You can find the loose python script on python-version directory.
> Each script can be used individually or in combination.


## License

Licensed under the [MIT License](LICENSE).
