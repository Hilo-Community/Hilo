//! The window title (`OSC 0` / `OSC 2`) and structured program status (`OSC 7501`) a program in
//! the terminal last set (`ESC ] <code > ; <payload> BEL`, or terminated by `ESC \`).
//!
//! Both are state, not scrollback: the last one written *is* the current one, however long ago it
//! was written. That makes them far better busy/idle and title signals than text on screen for a
//! TUI that only re-sends the cells that change:
//! - Codex sets its `OSC 0` / `OSC 2` title from its own task-running flag (a braille spinner
//!   frame while it works, `[ ! ] Action Required` while blocked, and a bare project/session title
//!   once it's done).
//! - Antigravity CLI (`agy`, when `AGY_CLI_OSC7501=on`) emits `OSC 7501` (`key=value` pairs
//!   joined by `:`), reporting `state=working|blocked|done|idle|error|clear` and Base64-encoded
//!   `title=<base64>` whenever the conversation has a title.

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;

/// Window titles are short; anything longer is treated as garbage and ignored rather than buffered.
const MAX_TITLE_BYTES: usize = 1024;
/// `OSC 7501` carries Base64-encoded `title=` (up to 192 UTF-8 bytes) and `msg=` (up to 2048 UTF-8
/// bytes) alongside `state=`, `id=`, `kind=`, `progress=` and `app=`.
const MAX_PROGRAM_STATUS_BYTES: usize = 4096;

/// What a title says about the program that set it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TitleActivity {
    /// Starts with a braille-pattern spinner frame (U+2800–U+28FF): Codex's title "activity" item
    /// while a task runs.
    Working,
    /// Codex's blinking "[ ! ] Action Required" / "[ . ] Action Required" prefix while a turn is
    /// blocked on the user (an approval, a question).
    AwaitingUser,
    /// Any other title, including an empty one.
    Other,
}

pub(super) fn title_activity(title: &str) -> TitleActivity {
    let title = title.trim_start();
    if title.starts_with("[ ! ] Action Required") || title.starts_with("[ . ] Action Required") {
        return TitleActivity::AwaitingUser;
    }
    match title.chars().next() {
        Some(first) if ('\u{2800}'..='\u{28FF}').contains(&first) => TitleActivity::Working,
        _ => TitleActivity::Other,
    }
}

/// Extracts the conversation name from the terminal title emitted by a recognized agent.
pub(super) fn conversation_title<'a>(
    agent: &str,
    title: &'a str,
    project: Option<&str>,
) -> Option<&'a str> {
    let title = title.trim().strip_prefix("● ").unwrap_or(title.trim());
    let title = match agent {
        "codex" => {
            let title = match title_activity(title) {
                TitleActivity::Working => title.get(title.chars().next()?.len_utf8()..)?.trim(),
                TitleActivity::AwaitingUser => title.split_once(" | ")?.1,
                TitleActivity::Other => title,
            };
            match title.rsplit_once(" | ") {
                Some((name, suffix)) if Some(suffix) == project => name,
                _ => title,
            }
        }
        "claude" => title.strip_prefix("✳ ").unwrap_or(title),
        _ => return None,
    }
    .trim();
    let generic = ["codex", "openai codex", "claude", "claude code"];
    (!title.is_empty()
        && !title.chars().any(char::is_control)
        && Some(title) != project
        && !generic.iter().any(|name| title.eq_ignore_ascii_case(name)))
    .then_some(title)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PayloadKind {
    Ignore,
    Title,
    ProgramStatus,
}

impl PayloadKind {
    fn max_bytes(self) -> usize {
        match self {
            Self::Ignore => 0,
            Self::Title => MAX_TITLE_BYTES,
            Self::ProgramStatus => MAX_PROGRAM_STATUS_BYTES,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProgramState {
    Working,
    Blocked,
    Done,
    Idle,
    Error,
    Clear,
}

struct ParsedProgramStatus {
    state: ProgramState,
    title: Option<String>,
}

fn decode_osc7501_base64_text(encoded: &str) -> Option<String> {
    let trimmed = encoded.trim_end_matches('=');
    if trimmed.is_empty() {
        return None;
    }
    let bytes = STANDARD_NO_PAD.decode(trimmed).ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let clean = text.trim();
    (!clean.is_empty() && !clean.chars().any(char::is_control)).then(|| clean.to_owned())
}

fn parse_program_status(payload: &[u8]) -> Option<ParsedProgramStatus> {
    let text = std::str::from_utf8(payload).ok()?;
    if text == "?" {
        return None;
    }
    let mut state = None;
    let mut title = None;
    for field in text.split(':') {
        let Some((key, value)) = field.split_once('=') else {
            continue;
        };
        match key {
            "state" => {
                state = Some(match value {
                    "working" => ProgramState::Working,
                    "blocked" => ProgramState::Blocked,
                    "done" => ProgramState::Done,
                    "idle" => ProgramState::Idle,
                    "error" => ProgramState::Error,
                    "clear" => ProgramState::Clear,
                    _ => return None,
                });
            }
            "title" => {
                title = decode_osc7501_base64_text(value);
            }
            _ => {}
        }
    }
    Some(ParsedProgramStatus {
        state: state?,
        title,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Ground,
    Escape,
    /// Inside `ESC ]`, reading the numeric command before `;`.
    Command {
        number: u32,
        has_digits: bool,
    },
    Payload {
        kind: PayloadKind,
    },
    /// Saw `ESC` inside a payload: `\` completes it (ST), anything else cancels it.
    PayloadEscape {
        kind: PayloadKind,
    },
}

/// Fed every byte the terminal receives, in order, possibly split at any point across calls.
#[derive(Debug)]
pub(super) struct TitleTracker {
    state: State,
    payload: Vec<u8>,
    overflowed: bool,
    latest: Option<String>,
    activity_seen: bool,
    program_status_seen: bool,
    program_turn_active: bool,
    program_title: Option<String>,
}

impl Default for TitleTracker {
    fn default() -> Self {
        Self {
            state: State::Ground,
            payload: Vec::new(),
            overflowed: false,
            latest: None,
            activity_seen: false,
            program_status_seen: false,
            program_turn_active: false,
            program_title: None,
        }
    }
}

impl TitleTracker {
    pub(super) fn feed(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.step(byte);
        }
    }

    /// The last title set since the last [`reset`](Self::reset), if any.
    pub(super) fn latest(&self) -> Option<&str> {
        self.latest.as_deref()
    }

    /// Whether any title since the last reset showed activity ([`TitleActivity::Working`] or
    /// [`TitleActivity::AwaitingUser`]) — proof that the program really reports its state there,
    /// so a plain title afterwards can be read as "idle" rather than "doesn't use the title".
    pub(super) fn activity_seen(&self) -> bool {
        self.activity_seen
    }

    /// Busy state reported over `OSC 7501` (`None` before any `OSC 7501` status packet).
    ///
    /// `state=working` starts/continues an active turn (`Some(true)`); a mid-turn `state=blocked`
    /// (waiting on a tool permission or user question) keeps the turn active until `done`, `idle`,
    /// `error` or `clear`, while a startup `state=blocked` (sign-in or folder-trust prompt before
    /// any turn ran) stays idle (`Some(false)`).
    pub(super) fn program_busy(&self) -> Option<bool> {
        self.program_status_seen.then_some(self.program_turn_active)
    }

    /// Conversation title last reported in `OSC 7501`'s `title=<base64>` field, if any.
    pub(super) fn program_title(&self) -> Option<&str> {
        self.program_title.as_deref()
    }

    /// Forgets the previous program's title and `OSC 7501` status, e.g. once it has exited, so
    /// the next one starts from nothing.
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }

    fn step(&mut self, byte: u8) {
        const ESC: u8 = 0x1b;
        const BEL: u8 = 0x07;
        self.state = match self.state {
            State::Ground => {
                if byte == ESC {
                    State::Escape
                } else {
                    State::Ground
                }
            }
            State::Escape => match byte {
                b']' => State::Command {
                    number: 0,
                    has_digits: false,
                },
                ESC => State::Escape,
                _ => State::Ground,
            },
            State::Command { number, has_digits } => match byte {
                b'0'..=b'9' => State::Command {
                    number: number
                        .saturating_mul(10)
                        .saturating_add(u32::from(byte - b'0')),
                    has_digits: true,
                },
                b';' => {
                    self.payload.clear();
                    self.overflowed = false;
                    let kind = match number {
                        0 | 2 if has_digits => PayloadKind::Title,
                        7501 if has_digits => PayloadKind::ProgramStatus,
                        _ => PayloadKind::Ignore,
                    };
                    State::Payload { kind }
                }
                BEL => State::Ground,
                ESC => State::Escape,
                _ => State::Payload {
                    kind: PayloadKind::Ignore,
                },
            },
            State::Payload { kind } => match byte {
                BEL => {
                    self.finish(kind);
                    State::Ground
                }
                ESC => State::PayloadEscape { kind },
                _ => {
                    let cap = kind.max_bytes();
                    if cap > 0 {
                        if self.payload.len() < cap {
                            self.payload.push(byte);
                        } else {
                            self.overflowed = true;
                        }
                    }
                    State::Payload { kind }
                }
            },
            State::PayloadEscape { kind } => {
                if byte == b'\\' {
                    self.finish(kind);
                    State::Ground
                } else {
                    // An ESC that is not ST cancels the OSC and starts a new escape sequence.
                    self.state = State::Escape;
                    self.step(byte);
                    return;
                }
            }
        };
    }

    fn finish(&mut self, kind: PayloadKind) {
        if self.overflowed {
            return;
        }
        match kind {
            PayloadKind::Ignore => {}
            PayloadKind::Title => {
                let title = String::from_utf8_lossy(&self.payload).into_owned();
                if title_activity(&title) != TitleActivity::Other {
                    self.activity_seen = true;
                }
                self.latest = Some(title);
            }
            PayloadKind::ProgramStatus => {
                let Some(parsed) = parse_program_status(&self.payload) else {
                    return;
                };
                self.program_status_seen = true;
                match parsed.state {
                    ProgramState::Working => {
                        self.program_turn_active = true;
                        self.program_title = parsed.title;
                    }
                    ProgramState::Blocked => {
                        // Keep `program_turn_active` as-is: true mid-turn, false on startup prompts.
                        self.program_title = parsed.title;
                    }
                    ProgramState::Done | ProgramState::Idle | ProgramState::Error => {
                        self.program_turn_active = false;
                        self.program_title = parsed.title;
                    }
                    ProgramState::Clear => {
                        self.program_turn_active = false;
                        self.program_title = None;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_the_conversation_title_without_activity_or_project() {
        let project = Some("Hilo");
        for title in [
            "Revisar el editor | Hilo",
            "⠋ Revisar el editor | Hilo",
            "[ ! ] Action Required | Revisar el editor | Hilo",
            "[ . ] Action Required | Revisar el editor | Hilo",
            "Revisar el editor",
        ] {
            assert_eq!(
                conversation_title("codex", title, project),
                Some("Revisar el editor")
            );
        }
        assert_eq!(conversation_title("codex", "⠋ Hilo", project), None);
        assert_eq!(conversation_title("claude", "✳ Claude Code", project), None);
        assert_eq!(
            conversation_title("claude", "✳ Revisar el editor", project),
            Some("Revisar el editor")
        );
        assert_eq!(conversation_title("claude", "One\nTwo", project), None);
    }

    #[test]
    fn reads_a_bel_terminated_osc_0_title() {
        let mut tracker = TitleTracker::default();
        tracker.feed(b"hello \x1b]0;agente_personal\x07 world");
        assert_eq!(tracker.latest(), Some("agente_personal"));
    }

    #[test]
    fn reads_an_st_terminated_osc_2_title() {
        let mut tracker = TitleTracker::default();
        tracker.feed(b"\x1b]2;my title\x1b\\");
        assert_eq!(tracker.latest(), Some("my title"));
    }

    #[test]
    fn a_title_split_across_reads_is_still_read_whole() {
        let mut tracker = TitleTracker::default();
        let bytes = "\x1b]0;\u{280b} agente_personal\x07".as_bytes();
        for chunk in bytes.chunks(1) {
            tracker.feed(chunk);
        }
        assert_eq!(tracker.latest(), Some("\u{280b} agente_personal"));
    }

    #[test]
    fn the_last_title_wins() {
        let mut tracker = TitleTracker::default();
        tracker.feed("\x1b]0;\u{2819} proj\x07".as_bytes());
        tracker.feed(b"\x1b]0;proj\x07");
        assert_eq!(tracker.latest(), Some("proj"));
    }

    #[test]
    fn other_osc_commands_and_csi_sequences_are_not_titles() {
        let mut tracker = TitleTracker::default();
        tracker.feed(b"\x1b]8;;https://example.com\x07link\x1b]8;;\x07\x1b[2J\x1b]1;icon\x07");
        assert_eq!(tracker.latest(), None);
    }

    #[test]
    fn an_escape_that_is_not_st_cancels_the_title() {
        let mut tracker = TitleTracker::default();
        tracker.feed(b"\x1b]0;half\x1b[0mrest\x07");
        assert_eq!(tracker.latest(), None);
    }

    #[test]
    fn an_oversized_title_is_ignored() {
        let mut tracker = TitleTracker::default();
        let mut bytes = b"\x1b]0;".to_vec();
        bytes.extend(vec![b'x'; MAX_TITLE_BYTES + 1]);
        bytes.push(0x07);
        tracker.feed(&bytes);
        assert_eq!(tracker.latest(), None);
    }

    #[test]
    fn classifies_codexs_working_awaiting_and_idle_titles() {
        assert_eq!(
            title_activity("\u{280b} agente_personal"),
            TitleActivity::Working
        );
        assert_eq!(
            title_activity("\u{28cf} agente_personal"),
            TitleActivity::Working
        );
        assert_eq!(
            title_activity("[ ! ] Action Required | agente_personal"),
            TitleActivity::AwaitingUser
        );
        assert_eq!(
            title_activity("[ . ] Action Required | agente_personal"),
            TitleActivity::AwaitingUser
        );
        assert_eq!(title_activity("agente_personal"), TitleActivity::Other);
        assert_eq!(title_activity(""), TitleActivity::Other);
        assert_eq!(title_activity("✳ Claude Code"), TitleActivity::Other);
    }

    #[test]
    fn activity_is_remembered_until_reset() {
        let mut tracker = TitleTracker::default();
        tracker.feed(b"\x1b]0;agente_personal\x07");
        assert!(
            !tracker.activity_seen(),
            "a plain title alone proves nothing"
        );
        tracker.feed("\x1b]0;\u{280b} agente_personal\x07".as_bytes());
        tracker.feed(b"\x1b]0;agente_personal\x07");
        assert!(tracker.activity_seen());
        assert_eq!(tracker.latest(), Some("agente_personal"));
        tracker.reset();
        assert!(!tracker.activity_seen());
        assert_eq!(tracker.latest(), None);
    }

    #[test]
    fn tracks_osc_7501_turn_lifecycle_and_base64_conversation_title() {
        use base64::engine::general_purpose::STANDARD;

        let mut tracker = TitleTracker::default();
        assert_eq!(tracker.program_busy(), None);
        assert_eq!(tracker.program_title(), None);

        // Startup capability query (`?`) and startup folder-trust `blocked` before any turn.
        tracker.feed(b"\x1b]7501;?\x07");
        assert_eq!(tracker.program_busy(), None);
        tracker.feed(b"\x1b]7501;state=blocked:kind=permission:app=agy\x07");
        assert_eq!(tracker.program_busy(), Some(false));
        assert_eq!(tracker.program_title(), None);

        // Idle at prompt before a title is generated.
        tracker.feed(b"\x1b]7501;state=idle:id=conv-1:app=agy\x07");
        assert_eq!(tracker.program_busy(), Some(false));
        assert_eq!(tracker.program_title(), None);

        // Turn starts, then auto-generated UTF-8 title arrives mid-turn (split across 1-byte reads).
        let encoded_title = STANDARD.encode("Añade una nota al README");
        let working =
            format!("\x1b]7501;state=working:id=conv-1:title={encoded_title}:app=agy\x07");
        for chunk in working.as_bytes().chunks(1) {
            tracker.feed(chunk);
        }
        assert_eq!(tracker.program_busy(), Some(true));
        assert_eq!(tracker.program_title(), Some("Añade una nota al README"));

        // Mid-turn tool permission prompt keeps the turn busy until the turn finishes.
        let blocked = format!(
            "\x1b]7501;state=blocked:id=conv-1:kind=permission:title={encoded_title}:app=agy\x1b\\"
        );
        tracker.feed(blocked.as_bytes());
        assert_eq!(tracker.program_busy(), Some(true));
        assert_eq!(tracker.program_title(), Some("Añade una nota al README"));

        // Turn finishes (`done`): idle again, keeping the conversation title.
        let done = format!("\x1b]7501;state=done:id=conv-1:title={encoded_title}:app=agy\x07");
        tracker.feed(done.as_bytes());
        assert_eq!(tracker.program_busy(), Some(false));
        assert_eq!(tracker.program_title(), Some("Añade una nota al README"));

        // Starting a fresh untitled conversation (`/new`) clears the previous title.
        tracker.feed(b"\x1b]7501;state=idle:id=conv-2:app=agy\x07");
        assert_eq!(tracker.program_busy(), Some(false));
        assert_eq!(tracker.program_title(), None);

        // `clear` and `reset` drop everything cleanly.
        tracker.feed(done.as_bytes());
        assert_eq!(tracker.program_title(), Some("Añade una nota al README"));
        tracker.feed(b"\x1b]7501;state=clear\x07");
        assert_eq!(tracker.program_busy(), Some(false));
        assert_eq!(tracker.program_title(), None);
        tracker.reset();
        assert_eq!(tracker.program_busy(), None);
    }
}
