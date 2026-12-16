//! Performance benchmarks for the editor's hot paths.
//!
//! These cover the pure work the performance review and the AI-feature work
//! identified as expensive: full-document color scans, session serialization,
//! indent detection, and text normalization. They run without a window; paths
//! that need GPUI entities live in the test harness instead.

use std::hint::black_box;
use std::ops::Range;

use agentcode::color_values;
use agentcode::diff;
use agentcode::file_index;
use agentcode::file_search;
use agentcode::line_ops;
use agentcode::minimap;
use agentcode::session::{Session, SessionTab};
use agentcode::storage;
use agentcode::text_format::{Indent, LineEnding, normalize};
use agentcode::word_complete;
use criterion::{Criterion, criterion_group, criterion_main};
use gpui::{HighlightStyle, Hsla, hsla};

/// Rough size of the color-scan budget: past this a document gets no swatches.
const SCAN_BUDGET: usize = 2 * 1024 * 1024;

fn sample_text(bytes: usize, colors: bool) -> String {
    // Pseudo-random-ish but deterministic text: lines of code-ish content, with
    // color values sprinkled in when `colors` is set.
    let mut text = String::with_capacity(bytes);
    let mut first = true;
    while text.len() < bytes {
        let line: String = if colors && !first {
            format!(
                "    color: rgb({}, {}, {}); // a comment line for the parser",
                12, 84, 200
            )
        } else {
            format!("    let value_{first} = compute({first});")
        };
        if text.len() + line.len() + 1 > bytes && !text.is_empty() {
            break;
        }
        text.push_str(&line);
        text.push('\n');
        first = false;
    }
    text
}

fn sample_crlf(text: &str) -> String {
    text.replace('\n', "\r\n")
}

fn sample_file_list(count: usize) -> Vec<std::path::PathBuf> {
    let roots = [
        "src/workspace",
        "src/editor",
        "crates/ui/src/components",
        "tests/fixtures",
        "docs/notes",
    ];
    let names = [
        "mod.rs",
        "lib.rs",
        "state.rs",
        "view.rs",
        "helpers.rs",
        "index.ts",
        "main.go",
        "README.md",
        "config.toml",
        "package.json",
    ];
    (0..count)
        .map(|i| {
            let root = roots[i % roots.len()];
            let name = names[i % names.len()];
            std::path::PathBuf::from(format!("{root}/feature_{i}/{name}"))
        })
        .collect()
}

fn sample_highlights(text: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    // Synthetic token-like spans: highlight short identifier runs.
    let mut styles = Vec::new();
    let mut i = 0;
    let bytes = text.as_bytes();
    let colors = [
        hsla(0.0, 0.7, 0.6, 1.0),
        hsla(0.3, 0.7, 0.6, 1.0),
        hsla(0.6, 0.7, 0.6, 1.0),
        hsla(0.8, 0.7, 0.6, 1.0),
    ];
    let mut color_ix = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            i += 1;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            let len = i - start;
            if len >= 3 {
                styles.push((
                    start..i,
                    HighlightStyle {
                        color: Some(colors[color_ix % colors.len()]),
                        ..HighlightStyle::default()
                    },
                ));
                color_ix += 1;
            }
        } else {
            i += 1;
        }
    }
    styles
}

fn bench_color_scan(c: &mut Criterion) {
    let plain = sample_text(SCAN_BUDGET, false);
    let colored = sample_text(SCAN_BUDGET, true);

    let mut group = c.benchmark_group("color_scan");
    group.bench_function("scan_2MiB_plain", |b| {
        b.iter(|| black_box(color_values::scan(black_box(&plain))))
    });
    group.bench_function("scan_2MiB_colored", |b| {
        b.iter(|| black_box(color_values::scan(black_box(&colored))))
    });
    group.finish();
}

fn bench_session_serialize(c: &mut Criterion) {
    let text = sample_text(256 * 1024, false);
    let session = Session {
        tabs: vec![SessionTab {
            path: None,
            untitled_number: 1,
            text: Some(text),
            disk_modified: None,
            color: None,
            cursor: 0,
            preview: false,
            line_ending: LineEnding::Lf,
        }],
        active: 0,
        folder: None,
        sidebar_open: false,
    };

    let mut group = c.benchmark_group("session_serialize");
    group.bench_function("to_json_256KiB_text", |b| {
        b.iter(|| black_box(storage::to_json(black_box(&session))))
    });
    group.finish();
}

fn bench_indent_detect(c: &mut Criterion) {
    let text = sample_text(256 * 1024, false);

    let mut group = c.benchmark_group("indent_detect");
    group.bench_function("detect_with_plain", |b| {
        b.iter(|| black_box(Indent::detect_with(black_box(&text), 4)))
    });
    group.finish();
}

fn bench_text_normalize(c: &mut Criterion) {
    let text = sample_text(256 * 1024, false);
    let crlf = sample_crlf(&text);

    let mut group = c.benchmark_group("text_format");
    group.bench_function("normalize_lf_only", |b| {
        b.iter(|| black_box(normalize(black_box(text.clone()))))
    });
    group.bench_function("normalize_crlf", |b| {
        b.iter(|| black_box(normalize(black_box(crlf.clone()))))
    });
    group.bench_function("detect_line_ending_crlf", |b| {
        b.iter(|| black_box(LineEnding::detect(black_box(&crlf))))
    });
    group.finish();
}

fn bench_file_index_rank(c: &mut Criterion) {
    let files = sample_file_list(50_000);

    let mut group = c.benchmark_group("file_index");
    group.bench_function("rank_50k_wsmod", |b| {
        b.iter(|| black_box(file_index::rank(black_box("wsmod"), black_box(&files), 50)))
    });
    group.bench_function("rank_50k_empty_query", |b| {
        b.iter(|| black_box(file_index::rank(black_box(""), black_box(&files), 50)))
    });
    group.finish();
}

fn bench_minimap_build(c: &mut Criterion) {
    let text = sample_text(256 * 1024, false);
    let styles = sample_highlights(&text);
    let default = Hsla::white();

    let mut group = c.benchmark_group("minimap");
    group.bench_function("build_lines_256KiB_no_styles", |b| {
        b.iter(|| black_box(minimap::build_lines(black_box(&text), &[], default)))
    });
    group.bench_function("build_lines_256KiB_styled", |b| {
        b.iter(|| {
            black_box(minimap::build_lines(
                black_box(&text),
                black_box(&styles),
                default,
            ))
        })
    });
    group.finish();
}

fn bench_word_complete(c: &mut Criterion) {
    let text = sample_text(256 * 1024, false);
    // Put the cursor at the end of a partial identifier.
    let mut with_prefix = text.clone();
    with_prefix.push_str("val");
    let cursor = with_prefix.len();
    let others = vec![sample_text(64 * 1024, false), sample_text(64 * 1024, false)];

    let mut group = c.benchmark_group("word_complete");
    group.bench_function("suggest_256KiB_local_hit", |b| {
        b.iter(|| {
            black_box(word_complete::suggest(
                black_box(&with_prefix),
                black_box(cursor),
                black_box(&[]),
            ))
        })
    });
    group.bench_function("suggest_256KiB_other_tabs", |b| {
        b.iter(|| {
            black_box(word_complete::suggest(
                black_box("zznope"),
                6,
                black_box(&others),
            ))
        })
    });
    group.finish();
}

fn bench_diff(c: &mut Criterion) {
    let old = sample_text(128 * 1024, false);
    let mut new = old.clone();
    // Make a small edit in the middle.
    let mid = new.len() / 2;
    if let Some(pos) = new[mid..].find("\n") {
        let at = mid + pos + 1;
        new.insert_str(at, "    let changed_value = compute(42);\n");
    }

    let mut group = c.benchmark_group("diff");
    group.bench_function("unified_128KiB_small_edit", |b| {
        b.iter(|| {
            black_box(diff::unified(
                black_box(&old),
                black_box(&new),
                "disk",
                "buffer",
            ))
        })
    });
    group.finish();
}

fn bench_line_ops(c: &mut Criterion) {
    let text = sample_text(256 * 1024, false);
    let mid = text.len() / 2;
    let start = text[..mid].rfind('\n').map_or(0, |i| i + 1);
    let end = text[mid..].find('\n').map_or(text.len(), |i| mid + i);
    let selection = start..end;

    let mut group = c.benchmark_group("line_ops");
    group.bench_function("duplicate_line_256KiB", |b| {
        b.iter(|| {
            black_box(line_ops::duplicate(
                black_box(&text),
                black_box(selection.clone()),
            ))
        })
    });
    group.bench_function("join_lines_256KiB", |b| {
        b.iter(|| {
            black_box(line_ops::join_lines(
                black_box(&text),
                black_box(selection.clone()),
            ))
        })
    });
    group.finish();
}

fn bench_file_search(c: &mut Criterion) {
    let dir = std::env::temp_dir().join("agentcode-bench-file-search");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut files = Vec::new();
    for i in 0..200 {
        let name = format!("file_{i}.rs");
        let mut content = String::new();
        for j in 0..200 {
            if j % 37 == 0 {
                content.push_str(&format!("fn target_name_{i}_{j}() {{ compute({j}); }}\n"));
            } else {
                content.push_str(&format!("fn value_{i}_{j}() {{ compute({j}); }}\n"));
            }
        }
        std::fs::write(dir.join(&name), &content).unwrap();
        files.push(std::path::PathBuf::from(name));
    }

    let mut group = c.benchmark_group("file_search");
    group.bench_function("search_200_files_hit", |b| {
        b.iter(|| {
            black_box(file_search::search(
                black_box(&dir),
                black_box(&files),
                black_box("target_name"),
                100,
                || false,
            ))
        })
    });
    group.bench_function("search_200_files_miss", |b| {
        b.iter(|| {
            black_box(file_search::search(
                black_box(&dir),
                black_box(&files),
                black_box("zzzz_not_present"),
                100,
                || false,
            ))
        })
    });
    group.finish();

    let _ = std::fs::remove_dir_all(&dir);
}

criterion_group!(
    benches,
    bench_color_scan,
    bench_session_serialize,
    bench_indent_detect,
    bench_text_normalize,
    bench_file_index_rank,
    bench_minimap_build,
    bench_word_complete,
    bench_diff,
    bench_line_ops,
    bench_file_search
);
criterion_main!(benches);
