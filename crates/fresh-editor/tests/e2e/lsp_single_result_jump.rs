//! A lookup whose answer is a single place jumps straight there.
//!
//! Find References and Go to Implementation used to hand *every* result set to
//! the `find_references` plugin, which opened a picker — even for one location,
//! where the picker is a keystroke asking the user to confirm the only
//! available answer. These tests pin the new behaviour: exactly one location
//! navigates, more than one still goes to the picker path.
//!
//! The responses are injected straight into the async bridge, the same way
//! `lsp.rs`'s pull-diagnostics tests do, so no language server (and no bash) is
//! involved and the tests run on every platform.

use crate::common::harness::{EditorTestHarness, HarnessOptions};
use fresh::services::async_bridge::AsyncMessage;

/// Marker text unique to each file, so "which buffer is on screen" is a
/// question the rendered output can answer.
const ORIGIN_MARKER: &str = "ORIGIN_FILE_MARKER";
const TARGET_MARKER: &str = "TARGET_FILE_MARKER";
const OTHER_MARKER: &str = "OTHER_FILE_MARKER";

struct Fixture {
    harness: EditorTestHarness,
    target: std::path::PathBuf,
    other: std::path::PathBuf,
    /// Dropping this deletes the files the jumps navigate to, turning every
    /// assertion into a vacuous pass against "file not found". Tests therefore
    /// hold the whole `Fixture` — destructuring it with `..` would drop this
    /// field at the binding, before the jump is ever attempted.
    _temp: tempfile::TempDir,
}

/// An editor with `origin.py` open and two other files on disk to navigate to.
/// Plugins stay off: the picker half of this behaviour lives in a plugin, and
/// with plugins disabled "did not jump" is observable as "the origin buffer is
/// still the one on screen" without depending on what that plugin would draw.
fn fixture() -> anyhow::Result<Fixture> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().canonicalize()?;

    let origin = root.join("origin.py");
    std::fs::write(
        &origin,
        format!("def caller():\n    pass  # {ORIGIN_MARKER}\n"),
    )?;
    let target = root.join("target.py");
    std::fs::write(
        &target,
        format!("def target():\n    pass  # {TARGET_MARKER}\n"),
    )?;
    let other = root.join("other.py");
    std::fs::write(
        &other,
        format!("def other():\n    pass  # {OTHER_MARKER}\n"),
    )?;

    let mut harness = EditorTestHarness::create(
        120,
        30,
        HarnessOptions::new()
            .with_working_dir(root)
            .with_empty_plugins_dir(),
    )?;
    harness.open_file(&origin)?;
    harness.render()?;
    harness.assert_screen_contains(ORIGIN_MARKER);

    Ok(Fixture {
        harness,
        target,
        other,
        _temp: temp,
    })
}

/// An `lsp_types::Location` pointing at the marker comment (line 1) of `path`.
fn location_in(path: &std::path::Path) -> lsp_types::Location {
    let position = lsp_types::Position {
        line: 1,
        character: 4,
    };
    lsp_types::Location {
        uri: fresh_core::file_uri::path_to_lsp_uri(path).expect("path is representable as a URI"),
        range: lsp_types::Range {
            start: position,
            end: position,
        },
    }
}

fn deliver(harness: &mut EditorTestHarness, message: AsyncMessage) -> anyhow::Result<()> {
    let bridge = harness
        .editor()
        .async_bridge()
        .expect("the test harness always builds an async bridge");
    bridge
        .sender()
        .send(message)
        .expect("the editor holds the receiver for the harness's lifetime");
    harness.process_async_and_render()
}

#[test]
fn one_reference_jumps_instead_of_asking() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    let window = fx.harness.editor_mut().active_window_mut();
    window.pending_references_request = Some(1);
    window.pending_references_symbol = "target".to_string();

    let location = location_in(&fx.target);
    deliver(
        &mut fx.harness,
        AsyncMessage::LspReferences {
            request_id: 1,
            locations: vec![location],
        },
    )?;

    // The sole reference is now the buffer on screen.
    fx.harness.assert_screen_contains(TARGET_MARKER);
    // ...and nothing asked the user to choose it.
    assert!(
        !fx.harness.editor().is_prompting(),
        "a single reference must not open a prompt"
    );

    Ok(())
}

#[test]
fn several_references_do_not_jump() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    let window = fx.harness.editor_mut().active_window_mut();
    window.pending_references_request = Some(2);
    window.pending_references_symbol = "target".to_string();

    let locations = vec![location_in(&fx.target), location_in(&fx.other)];
    deliver(
        &mut fx.harness,
        AsyncMessage::LspReferences {
            request_id: 2,
            locations,
        },
    )?;

    // Two answers is a real choice, so the editor must not pick one. The
    // origin buffer is still the one being edited.
    fx.harness.assert_screen_contains(ORIGIN_MARKER);
    fx.harness.assert_screen_not_contains(TARGET_MARKER);

    Ok(())
}

#[test]
fn one_implementation_jumps_instead_of_asking() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    let window = fx.harness.editor_mut().active_window_mut();
    window.pending_implementation_request = Some(3);
    window.pending_implementation_symbol = "Target".to_string();

    let location = location_in(&fx.target);
    deliver(
        &mut fx.harness,
        AsyncMessage::LspImplementation {
            request_id: 3,
            locations: vec![location],
        },
    )?;

    fx.harness.assert_screen_contains(TARGET_MARKER);
    assert!(
        !fx.harness.editor().is_prompting(),
        "a single implementation must not open a prompt"
    );

    Ok(())
}

#[test]
fn several_implementations_do_not_jump() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    let window = fx.harness.editor_mut().active_window_mut();
    window.pending_implementation_request = Some(4);
    window.pending_implementation_symbol = "Target".to_string();

    let locations = vec![location_in(&fx.target), location_in(&fx.other)];
    deliver(
        &mut fx.harness,
        AsyncMessage::LspImplementation {
            request_id: 4,
            locations,
        },
    )?;

    fx.harness.assert_screen_contains(ORIGIN_MARKER);
    fx.harness.assert_screen_not_contains(TARGET_MARKER);

    Ok(())
}

/// A response whose request id is not the one in flight is discarded — the
/// single-result jump must not turn a stale response into a surprise
/// navigation.
#[test]
fn a_stale_single_reference_does_not_jump() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    fx.harness
        .editor_mut()
        .active_window_mut()
        .pending_references_request = Some(10);

    let location = location_in(&fx.target);
    deliver(
        &mut fx.harness,
        AsyncMessage::LspReferences {
            request_id: 9,
            locations: vec![location],
        },
    )?;

    fx.harness.assert_screen_contains(ORIGIN_MARKER);
    fx.harness.assert_screen_not_contains(TARGET_MARKER);

    Ok(())
}
