//! Show Callers — the native call-hierarchy picker.
//!
//! Covers the response half of the feature: the LSP task flattens
//! `callHierarchy/incomingCalls` into `CallSite`s, and the editor either jumps
//! (one site) or opens a filterable picker whose rows carry their own target.
//!
//! The call sites are injected through the async bridge rather than produced by
//! a language server, so these run on every platform.

use crate::common::harness::{EditorTestHarness, HarnessOptions};
use crossterm::event::{KeyCode, KeyModifiers};
use fresh::services::async_bridge::{AsyncMessage, CallSite};

const ORIGIN_MARKER: &str = "ORIGIN_FILE_MARKER";
const ALPHA_MARKER: &str = "ALPHA_FILE_MARKER";
const BETA_MARKER: &str = "BETA_FILE_MARKER";

struct Fixture {
    harness: EditorTestHarness,
    alpha: std::path::PathBuf,
    beta: std::path::PathBuf,
    /// Dropping this deletes the files the picker navigates to, turning a
    /// "did we jump" assertion into a vacuous pass against "file not found".
    /// Tests hold the whole `Fixture`; destructuring with `..` would drop this
    /// at the binding, before any jump is attempted.
    _temp: tempfile::TempDir,
}

fn fixture() -> anyhow::Result<Fixture> {
    let temp = tempfile::TempDir::new()?;
    let root = temp.path().canonicalize()?;

    let origin = root.join("origin.cs");
    std::fs::write(&origin, format!("// {ORIGIN_MARKER}\nvoid Target() {{}}\n"))?;
    let alpha = root.join("alpha.cs");
    std::fs::write(&alpha, format!("// {ALPHA_MARKER}\nTarget();\nTarget();\n"))?;
    let beta = root.join("beta.cs");
    std::fs::write(&beta, format!("// {BETA_MARKER}\nTarget();\n"))?;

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
        alpha,
        beta,
        _temp: temp,
    })
}

fn call_site(name: &str, container: &str, path: &std::path::Path, line: u32) -> CallSite {
    CallSite {
        name: name.to_string(),
        container: container.to_string(),
        uri: fresh_core::file_uri::path_to_lsp_uri(path).expect("path is representable as a URI"),
        line,
        character: 0,
    }
}

fn deliver_callers(
    harness: &mut EditorTestHarness,
    request_id: u64,
    symbol: &str,
    call_sites: Vec<CallSite>,
) -> anyhow::Result<()> {
    harness
        .editor_mut()
        .active_window_mut()
        .pending_incoming_calls_request = Some(request_id);

    let bridge = harness
        .editor()
        .async_bridge()
        .expect("the test harness always builds an async bridge");
    bridge
        .sender()
        .send(AsyncMessage::LspIncomingCalls {
            request_id,
            symbol: symbol.to_string(),
            call_sites,
        })
        .expect("the editor holds the receiver for the harness's lifetime");
    harness.process_async_and_render()
}

/// Row labels currently in the picker, in display order.
fn rows(harness: &mut EditorTestHarness) -> Vec<String> {
    harness
        .api_mut()
        .modal_snapshot()
        .prompt
        .expect("a prompt is open")
        .suggestions
}

#[test]
fn several_call_sites_open_a_picker_grouped_by_file() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    // Deliberately out of order: the picker is expected to sort them, not to
    // echo whatever order the server walked its index in.
    let sites = vec![
        call_site("Gamma", "BetaService", &fx.beta, 1),
        call_site("Beta", "AlphaService", &fx.alpha, 2),
        call_site("Alpha", "AlphaService", &fx.alpha, 1),
    ];
    deliver_callers(&mut fx.harness, 1, "Target", sites)?;
    fx.harness.wait_for_prompt()?;

    let prompt = fx
        .harness
        .api_mut()
        .modal_snapshot()
        .prompt
        .expect("three call sites must open the picker");
    assert_eq!(prompt.prompt_type, "LspCallers");
    assert_eq!(prompt.selected_suggestion, Some(0));

    // Each row is described by its path *relative to the working directory*.
    // Asserting this pins a Windows-specific regression: the working dir can
    // be a verbatim path (`\\?\C:\…`) while a URI-derived path is not, and
    // the component-wise `strip_prefix` silently falls back to the absolute
    // path when the two disagree.
    let descriptions: Vec<String> = fx
        .harness
        .editor()
        .active_window()
        .prompt
        .as_ref()
        .expect("the picker is open")
        .suggestions
        .iter()
        .map(|s| s.description.clone().unwrap_or_default())
        .collect();
    assert_eq!(
        descriptions,
        vec![
            "alpha.cs:2".to_string(),
            "alpha.cs:3".to_string(),
            "beta.cs:2".to_string(),
        ]
    );

    // Grouped by file, then by line within the file: alpha.cs:2, alpha.cs:3,
    // beta.cs:2 (LSP lines are 0-indexed, the rows are 1-indexed).
    assert_eq!(
        prompt.suggestions,
        vec![
            "AlphaService.Alpha".to_string(),
            "AlphaService.Beta".to_string(),
            "BetaService.Gamma".to_string(),
        ]
    );

    // Nothing was navigated to: the picker is a question, not an answer.
    fx.harness.assert_screen_contains(ORIGIN_MARKER);

    Ok(())
}

/// Open a two-row picker and return the rows left after typing `query`.
///
/// Each case gets its own picker rather than backspacing one query out and
/// typing the next: an editing transition through the empty query is a
/// different behaviour from filtering, and mixing the two into one test made
/// the second assertion depend on all of the first case's keystrokes having
/// landed.
fn rows_after_typing(query: &str, request_id: u64) -> anyhow::Result<Vec<String>> {
    let mut fx = fixture()?;

    let sites = vec![
        call_site("Alpha", "AlphaService", &fx.alpha, 1),
        call_site("Gamma", "BetaService", &fx.beta, 1),
    ];
    deliver_callers(&mut fx.harness, request_id, "Target", sites)?;
    // The picker is built while draining the bridge, which is not guaranteed
    // to have happened by the time `process_async_and_render` returns. Typing
    // before it exists sends the query to the buffer instead, and the
    // assertion then sees an unfiltered list — a ~20% flake under parallel
    // test execution before this wait was added.
    fx.harness.wait_for_prompt()?;
    assert_eq!(
        rows(&mut fx.harness).len(),
        2,
        "both call sites should be listed before filtering"
    );

    fx.harness.type_text(query)?;
    fx.harness.render()?;
    Ok(rows(&mut fx.harness))
}

#[test]
fn typing_filters_the_picker_by_caller_name() -> anyhow::Result<()> {
    assert_eq!(
        rows_after_typing("Gamma", 2)?,
        vec!["BetaService.Gamma".to_string()]
    );
    Ok(())
}

/// The description (the calling file and line) is matched as well as the row
/// text, which is the whole point of filtering with `match_description`.
#[test]
fn typing_filters_the_picker_by_calling_file() -> anyhow::Result<()> {
    assert_eq!(
        rows_after_typing("alpha.cs", 6)?,
        vec!["AlphaService.Alpha".to_string()]
    );
    Ok(())
}

#[test]
fn confirming_a_row_opens_that_call_site() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    let sites = vec![
        call_site("Alpha", "AlphaService", &fx.alpha, 1),
        call_site("Gamma", "BetaService", &fx.beta, 1),
    ];
    deliver_callers(&mut fx.harness, 3, "Target", sites)?;
    fx.harness.wait_for_prompt()?;

    // Narrow to the beta.cs row and take it.
    fx.harness.type_text("Gamma")?;
    fx.harness.render()?;
    fx.harness.send_key(KeyCode::Enter, KeyModifiers::NONE)?;
    fx.harness.process_async_and_render()?;

    assert!(
        !fx.harness.editor().is_prompting(),
        "confirming must close the picker"
    );
    fx.harness.assert_screen_contains(BETA_MARKER);

    Ok(())
}

#[test]
fn one_call_site_jumps_without_a_picker() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    let sites = vec![call_site("Gamma", "BetaService", &fx.beta, 1)];
    deliver_callers(&mut fx.harness, 4, "Target", sites)?;

    fx.harness.assert_screen_contains(BETA_MARKER);
    assert!(
        !fx.harness.editor().is_prompting(),
        "a single call site must not open a prompt"
    );

    Ok(())
}

#[test]
fn no_call_sites_opens_nothing() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    deliver_callers(&mut fx.harness, 5, "Target", Vec::new())?;

    assert!(
        !fx.harness.editor().is_prompting(),
        "an empty result must not open an empty picker"
    );
    fx.harness.assert_screen_contains(ORIGIN_MARKER);

    Ok(())
}

/// A response for a request that is no longer in flight is dropped, so a slow
/// server cannot pop a picker over whatever the user moved on to.
#[test]
fn a_stale_response_is_ignored() -> anyhow::Result<()> {
    let mut fx = fixture()?;

    fx.harness
        .editor_mut()
        .active_window_mut()
        .pending_incoming_calls_request = Some(20);

    let sites = vec![
        call_site("Alpha", "AlphaService", &fx.alpha, 1),
        call_site("Gamma", "BetaService", &fx.beta, 1),
    ];
    let bridge = fx
        .harness
        .editor()
        .async_bridge()
        .expect("the test harness always builds an async bridge");
    bridge
        .sender()
        .send(AsyncMessage::LspIncomingCalls {
            request_id: 19,
            symbol: "Target".to_string(),
            call_sites: sites,
        })
        .expect("the editor holds the receiver for the harness's lifetime");
    fx.harness.process_async_and_render()?;

    assert!(
        !fx.harness.editor().is_prompting(),
        "a stale call-hierarchy response must not open a picker"
    );

    Ok(())
}
