//! On-disk cache for the TypeScript→JavaScript prepare step.
//!
//! Every launch re-parses each plugin twice with oxc — once for the
//! isolated-declarations emit and once for the transpile — even though the
//! plugin sources have not changed since the last launch. On a thin-and-light
//! laptop that is the largest single block of startup latency after QuickJS
//! execution itself.
//!
//! The output of both steps is a pure function of (source bytes, filename), so
//! it is cached on disk under a SHA-256 of exactly those inputs plus this
//! module's format version and the crate version. Nothing can go stale: an
//! edited plugin, a new Fresh release, or a change to this file's encoding all
//! produce a different key, and a key that does not exist is simply a miss.
//!
//! Every failure path — unreadable cache dir, truncated entry, denied write —
//! degrades to "compute it the slow way". The cache is never load-bearing.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use sha2::{Digest, Sha256};

/// Hits since the last [`take_hits`], so a load pass can report how much of
/// itself it skipped. Without this the cache is invisible in the logs and
/// nobody can tell a working cache from a silently broken one.
static HITS: AtomicUsize = AtomicUsize::new(0);

/// Read and reset the hit counter.
pub(crate) fn take_hits() -> usize {
    HITS.swap(0, Ordering::Relaxed)
}

/// Bump when the meaning of a cached entry changes (different oxc options,
/// different post-processing), so old entries are ignored rather than
/// misinterpreted.
const FORMAT_VERSION: u32 = 1;

/// A cached prepare result: the transpiled module plus its `.d.ts` emit.
pub(crate) struct Cached {
    pub js_code: String,
    pub declarations: String,
}

/// Content key for a plugin's prepare result, or `None` when the result is not
/// a pure function of this one file and therefore must not be cached.
///
/// A plugin with ES imports is bundled from its entire import graph, so its
/// JavaScript depends on files this key never sees; caching it under a hash of
/// the entry point alone would serve stale output after an edit to `lib/`.
///
/// Callers take the key before transpiling — the source string is consumed by
/// the non-TypeScript path — and then use it for both halves of the round
/// trip.
pub(crate) fn key(source: &str, filename: &str) -> Option<String> {
    if !filename.ends_with(".ts") || fresh_parser_js::has_es_imports(source) {
        return None;
    }
    Some(digest(source, filename))
}

/// Cache root, resolved once. `None` disables caching for the process.
fn cache_dir() -> Option<&'static PathBuf> {
    static DIR: OnceLock<Option<PathBuf>> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = dirs::cache_dir()?
            .join("fresh")
            .join("plugin-js-cache")
            .join(env!("CARGO_PKG_VERSION"));
        match std::fs::create_dir_all(&dir) {
            Ok(()) => Some(dir),
            Err(e) => {
                tracing::debug!("plugin transpile cache unavailable at {:?}: {}", dir, e);
                None
            }
        }
    })
    .as_ref()
}

/// SHA-256 rather than a fast hash because a collision here would silently
/// execute another plugin's code.
fn digest(source: &str, filename: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(FORMAT_VERSION.to_le_bytes());
    hasher.update(env!("CARGO_PKG_VERSION").as_bytes());
    hasher.update([0]);
    hasher.update(filename.as_bytes());
    hasher.update([0]);
    hasher.update(source.as_bytes());

    const HEX: &[u8; 16] = b"0123456789abcdef";
    let digest = hasher.finalize();
    let mut encoded = String::with_capacity(digest.len() * 2);
    for byte in digest {
        encoded.push(HEX[(byte >> 4) as usize] as char);
        encoded.push(HEX[(byte & 0x0f) as usize] as char);
    }
    encoded
}

fn paths(dir: &Path, key: &str) -> (PathBuf, PathBuf) {
    (dir.join(format!("{key}.js")), dir.join(format!("{key}.dts")))
}

/// Look up a previously prepared plugin. Both halves must be present: a
/// half-written pair is treated as a miss.
pub(crate) fn load(key: &str) -> Option<Cached> {
    let dir = cache_dir()?;
    let (js_path, dts_path) = paths(dir, key);

    let js_code = std::fs::read_to_string(js_path).ok()?;
    let declarations = std::fs::read_to_string(dts_path).ok()?;

    HITS.fetch_add(1, Ordering::Relaxed);
    Some(Cached {
        js_code,
        declarations,
    })
}

/// Publish a prepare result.
///
/// Written to a unique temporary file and renamed into place, so a reader
/// never observes a partially written entry and two processes preparing the
/// same plugin cannot interleave. Errors are logged at debug and dropped —
/// a cache that cannot be written is not a reason to fail a launch.
pub(crate) fn store(key: &str, js_code: &str, declarations: &str) {
    let Some(dir) = cache_dir() else {
        return;
    };
    let (js_path, dts_path) = paths(dir, key);

    // The declarations half lands first: `load` requires both, so publishing
    // the `.js` last means the pair becomes visible only when it is complete.
    if write_atomic(dir, &dts_path, key, "dts", declarations.as_bytes()) {
        write_atomic(dir, &js_path, key, "js", js_code.as_bytes());
    }
}

fn write_atomic(dir: &Path, final_path: &Path, key: &str, kind: &str, bytes: &[u8]) -> bool {
    let unique = format!(
        "{key}.{kind}.{}.{}.tmp",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0)
    );
    let tmp = dir.join(unique);

    let written = std::fs::File::create(&tmp).and_then(|mut f| {
        f.write_all(bytes)?;
        f.sync_all()
    });
    if let Err(e) = written {
        tracing::debug!("plugin transpile cache write failed: {}", e);
        let _ = std::fs::remove_file(&tmp);
        return false;
    }

    // Windows `rename` fails when the destination exists; a destination that
    // already exists holds identical content (the key is its hash), so losing
    // that race is success.
    match std::fs::rename(&tmp, final_path) {
        Ok(()) => true,
        Err(_) if final_path.exists() => {
            let _ = std::fs::remove_file(&tmp);
            true
        }
        Err(e) => {
            tracing::debug!("plugin transpile cache publish failed: {}", e);
            let _ = std::fs::remove_file(&tmp);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::key;

    /// The whole safety argument for this cache is that the key changes
    /// whenever the prepared output would. These pin that down; the
    /// filesystem half is failure-safe by construction (a missing or
    /// unreadable entry is a miss) and is left to the integration path.
    const TS: &str = "plugin.ts";

    #[test]
    fn javascript_is_not_cached() {
        // Only the TypeScript path pays for oxc, and a `.js` plugin's
        // "transpile" is the source itself.
        assert!(key("const editor = getEditor();", "plugin.js").is_none());
    }

    #[test]
    fn es_imports_are_not_cached() {
        // Bundled from an import graph this key never sees, so a hit would
        // survive an edit to the imported file.
        assert!(key("import { Finder } from \"./lib/finder.ts\";\n", TS).is_none());
    }

    #[test]
    fn plain_typescript_is_cached() {
        assert!(key("const x: number = 1;", TS).is_some());
    }

    #[test]
    fn same_input_gives_same_key() {
        assert_eq!(key("const x: number = 1;", TS), key("const x: number = 1;", TS));
    }

    #[test]
    fn edited_source_gives_a_different_key() {
        assert_ne!(key("const x: number = 1;", TS), key("const x: number = 2;", TS));
    }

    #[test]
    fn one_byte_of_whitespace_gives_a_different_key() {
        assert_ne!(key("const x = 1;", TS), key("const x = 1; ", TS));
    }

    #[test]
    fn filename_is_part_of_the_key() {
        // oxc is handed the filename, so two plugins with identical bodies
        // must not share an entry.
        assert_ne!(key("const x = 1;", "a.ts"), key("const x = 1;", "b.ts"));
    }
}
