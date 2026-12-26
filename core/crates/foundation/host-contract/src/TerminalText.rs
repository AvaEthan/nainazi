//! Shared terminal transcript rendering, independent of platform I/O and scheduling.
#![allow(non_snake_case)]

use crate::{HostError, HostResult};
use std::collections::VecDeque;
use std::sync::Mutex;

/// Finds the final complete protocol marker without matching an empty delimiter.
pub fn rfindBytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || haystack.len() < needle.len() {
        return None;
    }
    haystack.windows(needle.len()).rposition(|window| window == needle)
}

/// Retains output up to the owning terminal's explicit byte capacity.
pub fn appendPtyOutput(output: &Mutex<VecDeque<u8>>, data: &[u8], capacity: usize) {
    if let Ok(mut buffer) = output.lock() {
        buffer.extend(data.iter().copied());
        while buffer.len() > capacity {
            buffer.pop_front();
        }
    }
}

/// Removes the submitted command's single-line echo from a POSIX transcript.
pub fn dropCommandEcho(value: String, command: &str) -> String {
    let mut lines = value.lines().map(str::to_string).collect::<Vec<_>>();
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    if lines.first().is_some_and(|line| {
        let line = line.trim_end();
        let command = command.trim();
        line == command || line.ends_with(command)
    }) {
        lines.remove(0);
    }
    lines.join("\n").trim().to_string()
}

/// Parses the shell protocol's signed exit status while preserving its diagnostic.
pub fn parseExitCode(exitCodeText: &str) -> HostResult<i32> {
    exitCodeText.trim().parse::<i32>().map_err(|error| {
        HostError::new(format!("Invalid terminal exit code marker '{exitCodeText}': {error}"))
    })
}

/// Trims a required terminal text parameter and retains its public error message.
pub fn nonBlank(value: &str, paramName: &str) -> HostResult<String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(HostError::new(format!("{paramName} parameter is required")));
    }
    Ok(trimmed.to_string())
}

/// Tracks the cursor used to answer terminal position queries.
#[derive(Debug)]
pub struct PtyCursor {
    pub row: usize,
    pub col: usize,
}

/// Advances the terminal cursor for ordinary output bytes.
pub fn updatePtyCursor(cursorState: &Mutex<PtyCursor>, value: u8) {
    if let Ok(mut cursor) = cursorState.lock() {
        match value {
            b'\r' => cursor.col = 1,
            b'\n' => {
                cursor.row += 1;
                cursor.col = 1;
            }
            8 => {
                if cursor.col > 1 {
                    cursor.col -= 1;
                }
            }
            0x20..=0x7e => cursor.col += 1,
            _ => {}
        }
    }
}

/// Visits printable output and cursor queries while skipping shell markers and escape payloads.
pub fn scanPtyOutput(
    data: &[u8],
    mut onCursorQuery: impl FnMut() -> HostResult<()>,
    mut onByte: impl FnMut(u8),
) -> HostResult<()> {
    let mut index = 0usize;
    while index < data.len() {
        if data[index..].starts_with(b"\x1b[6n") {
            onCursorQuery()?;
            index += 4;
            continue;
        }
        if data[index..].starts_with(b"\x1b]133;OperitPrompt=") {
            let payloadStart = index + b"\x1b]133;OperitPrompt=".len();
            if let Some(relativeEnd) = data[payloadStart..].iter().position(|value| *value == 7) {
                index = payloadStart + relativeEnd + 1;
                continue;
            }
        }
        if data[index] == b'\x1b' && index + 1 < data.len() {
            match data[index + 1] {
                b'[' => {
                    index += 2;
                    while index < data.len() {
                        let value = data[index];
                        index += 1;
                        if value >= b'@' && value <= b'~' {
                            break;
                        }
                    }
                    continue;
                }
                b']' => {
                    index += 2;
                    while index < data.len() {
                        let value = data[index];
                        index += 1;
                        if value == 7 {
                            break;
                        }
                    }
                    continue;
                }
                _ => {}
            }
        }
        onByte(data[index]);
        index += 1;
    }
    Ok(())
}

/// Removes complete shell protocol markers while preserving partial terminal frames.
pub fn stripPtyPromptMarkers(raw: &[u8]) -> Vec<u8> {
    const PREFIX: &[u8] = b"\x1b]133;OperitPrompt=";
    let mut output = Vec::with_capacity(raw.len());
    let mut index = 0usize;
    while index < raw.len() {
        if raw[index..].starts_with(PREFIX) {
            let payloadStart = index + PREFIX.len();
            if let Some(relativeEnd) = raw[payloadStart..].iter().position(|value| *value == 7) {
                index = payloadStart + relativeEnd + 1;
                continue;
            }
        }
        output.push(raw[index]);
        index += 1;
    }
    output
}

const OPERIT_PROMPT_PREFIX: &[u8] = b"\x1b]133;OperitPrompt=";

fn isValidPromptMarkerPayload(payload: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(payload) else {
        return false;
    };
    let Some((cwd_b64, code_text)) = text.rsplit_once(':') else {
        return false;
    };
    use base64::Engine;
    if base64::engine::general_purpose::STANDARD.decode(cwd_b64.as_bytes()).is_err() {
        return false;
    }
    code_text.parse::<i32>().is_ok()
}

/// Collects `(start, end)` spans of well-formed, BEL-terminated prompt markers.
///
/// A malformed prefix whose BEL belongs to a later valid marker never swallows that
/// inner marker: whenever a second prefix appears before BEL, the outer prefix is
/// treated as malformed and scanning resumes from the inner prefix.
fn completePromptMarkerSpans(raw: &[u8]) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut index = 0usize;
    while index + OPERIT_PROMPT_PREFIX.len() <= raw.len() {
        if !raw[index..].starts_with(OPERIT_PROMPT_PREFIX) {
            index += 1;
            continue;
        }
        let payload_start = index + OPERIT_PROMPT_PREFIX.len();
        let next_prefix = raw[payload_start..]
            .windows(OPERIT_PROMPT_PREFIX.len())
            .position(|w| w == OPERIT_PROMPT_PREFIX)
            .map(|rel| payload_start + rel);
        let bel = raw[payload_start..].iter().position(|b| *b == 7).map(|rel| payload_start + rel);
        match (next_prefix, bel) {
            (_, None) => break,
            (Some(next), Some(bel_pos)) if next < bel_pos => {
                index = next;
            }
            (_, Some(bel_pos)) => {
                if isValidPromptMarkerPayload(&raw[payload_start..bel_pos]) {
                    spans.push((index, bel_pos + 1));
                }
                index = bel_pos + 1;
            }
        }
    }
    spans
}

/// Finds the latest complete, valid OperitPrompt marker start offset in `raw`.
pub fn lastValidPromptMarkerStart(raw: &[u8]) -> Option<usize> {
    completePromptMarkerSpans(raw).last().map(|span| span.0)
}

/// Completion result for a command submitted with the per-invocation end sentinel.
pub struct CommandCompletionMarker {
    /// End offset (exclusive) of user command output, before the sentinel's leading newline.
    pub outputEnd: usize,
    /// Start offset of the `OperitPrompt` marker emitted after the sentinel.
    pub promptMarkerStart: usize,
    /// True exit code captured immediately after the command group (never `printf`'s).
    pub exitCode: i32,
}

/// Generates a unique hex nonce for one command invocation without extra dependencies.
pub fn nextCommandNonce() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{:016x}", nanos.rotate_left(13) ^ seq.wrapping_mul(0x9E3779B97F4A7C15))
}

/// Builds a single-group shell submission whose completion is announced by a unique nonce token.
///
/// The commandLine is single-quoted (with `\''` escaping) inside `eval` so user syntax errors
/// return exit status 2 at runtime without aborting the outer `;` list. `$?` is captured
/// immediately into `__operit_ec` before any `PROMPT_COMMAND` hook can clobber it, and `printf`
/// assembles the token `__OPERIT_DONE_<nonce>__` from separate arguments so the echoed input
/// line never contains the assembled token.
pub fn buildCommandCompletionLine(commandLine: &str, nonce: &str) -> String {
    // Wrap in single-quoted `eval` so shell syntax errors inside the user's command are
    // reported at RUNTIME by eval (exit status 2) rather than aborting parsing of the
    // outer list, guaranteeing the sentinel `printf` always runs.
    let quoted = format!("'{}'", commandLine.replace('\'', "'\\''"));
    format!(
        "eval {quoted} ; __operit_ec=$? ; printf '\\n__OPERIT_%s_%s__%s\\n' DONE {nonce} \"$__operit_ec\""
    )
}

/// Finds the completion of a command by its unique end sentinel followed by a valid prompt marker.
///
/// Stateless and immune to front-buffer trimming, initial prompt delay (before OR after echo),
/// command echo wrapping, PS1 contents, and multiline commands: the nonce token is only emitted
/// by `printf` AFTER the command group exits, and the following `OperitPrompt` marker is the
/// shell's own prompt for that exact submission.
pub fn findCommandCompletion(raw: &[u8], nonce: &str) -> Option<CommandCompletionMarker> {
    if nonce.is_empty() || !nonce.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let token = format!("__OPERIT_DONE_{nonce}__").into_bytes();
    let spans = completePromptMarkerSpans(raw);
    let mut search_from = 0usize;
    while search_from + token.len() <= raw.len() {
        let rel = raw[search_from..].windows(token.len()).position(|w| w == token)?;
        let pos = search_from + rel;
        let digits_start = pos + token.len();
        let mut cursor = digits_start;
        if cursor < raw.len() && raw[cursor] == b'-' {
            cursor += 1;
        }
        let digits_begin = cursor;
        while cursor < raw.len() && raw[cursor].is_ascii_digit() {
            cursor += 1;
        }
        let after_digits = cursor;
        if cursor < raw.len() && raw[cursor] == b'\r' {
            cursor += 1;
        }
        let valid_line_end = if cursor < raw.len() && raw[cursor] == b'\n' {
            Some(cursor + 1)
        } else {
            None
        };
        if let Some(line_end) = valid_line_end {
            if cursor > digits_begin {
                if let Ok(code_str) = std::str::from_utf8(&raw[digits_start..after_digits]) {
                    if let Ok(exit_code) = code_str.parse::<i32>() {
                        if let Some((prompt_start, _)) = spans.iter().find(|(s, _)| *s >= line_end) {
                            let mut output_end = pos;
                            while output_end > 0 && (raw[output_end - 1] == b'\r' || raw[output_end - 1] == b'\n') {
                                output_end -= 1;
                            }
                            return Some(CommandCompletionMarker {
                                outputEnd: output_end,
                                promptMarkerStart: *prompt_start,
                                exitCode: exit_code,
                            });
                        }
                    }
                }
            }
        }
        search_from = pos + 1;
    }
    None
}

/// Removes cursor position queries from captured terminal transcripts.
pub fn stripPtyDeviceStatusReports(raw: &[u8]) -> Vec<u8> {
    let mut output = Vec::with_capacity(raw.len());
    let mut index = 0usize;
    while index < raw.len() {
        if raw[index..].starts_with(b"\x1b[6n") {
            index += 4;
            continue;
        }
        output.push(raw[index]);
        index += 1;
    }
    output
}

#[derive(Default)]
struct TerminalTextRenderer {
    lines: Vec<Vec<char>>,
    row: usize,
    col: usize,
    savedRow: usize,
    savedCol: usize,
}

impl TerminalTextRenderer {
    /// Starts a transcript at its first empty line.
    fn new() -> Self {
        Self {
            lines: vec![Vec::new()],
            row: 0,
            col: 0,
            savedRow: 0,
            savedCol: 0,
        }
    }

    /// Applies printable characters and control sequences in their original order.
    fn write(&mut self, value: &str) {
        let chars = value.chars().collect::<Vec<_>>();
        let mut index = 0usize;
        while index < chars.len() {
            let ch = chars[index];
            if ch == '\x1b' {
                index = self.consumeEscape(&chars, index);
                continue;
            }
            self.writeChar(ch);
            index += 1;
        }
    }

    /// Returns the rendered transcript with explicit line separators.
    fn text(&self) -> String {
        self.lines
            .iter()
            .map(|line| line.iter().collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Dispatches escape sequences and cursor save or restore commands.
    fn consumeEscape(&mut self, chars: &[char], index: usize) -> usize {
        if index + 1 >= chars.len() {
            return index + 1;
        }
        match chars[index + 1] {
            '[' => self.consumeCsi(chars, index + 2),
            ']' => self.consumeOsc(chars, index + 2),
            '7' => {
                self.savedRow = self.row;
                self.savedCol = self.col;
                index + 2
            }
            '8' => {
                self.row = self.savedRow;
                self.col = self.savedCol;
                self.ensureCursorLine();
                index + 2
            }
            _ => index + 2,
        }
    }

    /// Consumes terminal metadata through its bell or string terminator.
    fn consumeOsc(&mut self, chars: &[char], mut index: usize) -> usize {
        while index < chars.len() {
            let ch = chars[index];
            index += 1;
            if ch == '\x07' {
                break;
            }
            if ch == '\x1b' && index < chars.len() && chars[index] == '\\' {
                index += 1;
                break;
            }
        }
        index
    }

    /// Parses one complete cursor or erasure command.
    fn consumeCsi(&mut self, chars: &[char], mut index: usize) -> usize {
        let start = index;
        while index < chars.len() {
            let ch = chars[index];
            index += 1;
            if ch >= '@' && ch <= '~' {
                let params = chars[start..index - 1].iter().collect::<String>();
                self.applyCsi(&params, ch);
                break;
            }
        }
        index
    }

    /// Applies the existing transcript cursor and erasure semantics.
    fn applyCsi(&mut self, params: &str, command: char) {
        let values = csiParams(params);
        match command {
            'A' => self.moveRowUp(csiValue(&values, 0, 1)),
            'B' => self.moveRowDown(csiValue(&values, 0, 1)),
            'C' => self.col += csiValue(&values, 0, 1),
            'D' => self.col = self.col.saturating_sub(csiValue(&values, 0, 1)),
            'G' => self.col = csiValue(&values, 0, 1).saturating_sub(1),
            'H' | 'f' => {
                self.row = csiValue(&values, 0, 1).saturating_sub(1);
                self.col = csiValue(&values, 1, 1).saturating_sub(1);
                self.ensureCursorLine();
            }
            'J' => self.eraseDisplay(csiValue(&values, 0, 0)),
            'K' => self.eraseLine(csiValue(&values, 0, 0)),
            'X' => self.eraseChars(csiValue(&values, 0, 1)),
            's' => {
                self.savedRow = self.row;
                self.savedCol = self.col;
            }
            'u' => {
                self.row = self.savedRow;
                self.col = self.savedCol;
                self.ensureCursorLine();
            }
            _ => {}
        }
    }

    /// Handles terminal controls before adding printable characters.
    fn writeChar(&mut self, ch: char) {
        match ch {
            '\r' => self.col = 0,
            '\n' => {
                self.row += 1;
                self.col = 0;
                self.ensureCursorLine();
            }
            '\x08' => {
                self.col = self.col.saturating_sub(1);
            }
            '\t' => {
                let nextStop = ((self.col / 8) + 1) * 8;
                while self.col < nextStop {
                    self.putChar(' ');
                }
            }
            _ if ch.is_control() => {}
            _ => self.putChar(ch),
        }
    }

    /// Writes a cell at the current cursor and advances one column.
    fn putChar(&mut self, ch: char) {
        self.ensureCursorLine();
        let line = &mut self.lines[self.row];
        while line.len() < self.col {
            line.push(' ');
        }
        if line.len() == self.col {
            line.push(ch);
        } else {
            line[self.col] = ch;
        }
        self.col += 1;
    }

    /// Moves upward without crossing the beginning of the transcript.
    fn moveRowUp(&mut self, count: usize) {
        self.row = self.row.saturating_sub(count);
        self.ensureCursorLine();
    }

    /// Moves downward while retaining intervening empty lines.
    fn moveRowDown(&mut self, count: usize) {
        self.row += count;
        self.ensureCursorLine();
    }

    /// Erases the requested transcript region using the existing cursor rules.
    fn eraseDisplay(&mut self, mode: usize) {
        match mode {
            0 => {
                self.eraseLine(0);
                self.lines.truncate(self.row + 1);
            }
            1 => {
                for row in 0..self.row {
                    self.lines[row].clear();
                }
                self.eraseLine(1);
            }
            2 | 3 => {
                self.lines.clear();
                self.lines.push(Vec::new());
                self.row = 0;
                self.col = 0;
            }
            _ => {}
        }
    }

    /// Erases the selected part of the current line.
    fn eraseLine(&mut self, mode: usize) {
        self.ensureCursorLine();
        let line = &mut self.lines[self.row];
        match mode {
            0 => {
                if self.col < line.len() {
                    line.truncate(self.col);
                }
            }
            1 => {
                let end = self.col.min(line.len());
                for cell in &mut line[..end] {
                    *cell = ' ';
                }
            }
            2 => line.clear(),
            _ => {}
        }
    }

    /// Replaces existing cells in the requested range with spaces.
    fn eraseChars(&mut self, count: usize) {
        self.ensureCursorLine();
        let line = &mut self.lines[self.row];
        let start = self.col.min(line.len());
        let end = start.saturating_add(count).min(line.len());
        for cell in &mut line[start..end] {
            *cell = ' ';
        }
    }

    /// Materializes empty lines up to the current cursor row.
    fn ensureCursorLine(&mut self) {
        while self.lines.len() <= self.row {
            self.lines.push(Vec::new());
        }
    }
}

/// Renders terminal controls independently of platform I/O and scheduling.
pub fn renderTerminalText(value: &str) -> String {
    let mut renderer = TerminalTextRenderer::new();
    renderer.write(value);
    renderer.text()
}

/// Decodes optional CSI parameters without changing their default semantics.
pub fn csiParams(params: &str) -> Vec<Option<usize>> {
    let params = params
        .trim_start_matches('?')
        .trim_start_matches('>')
        .trim_start_matches('!');
    params
        .split(';')
        .map(|value| {
            if value.is_empty() {
                None
            } else {
                value.parse::<usize>().ok()
            }
        })
        .collect()
}

/// Applies the terminal default when a CSI value is omitted.
pub fn csiValue(values: &[Option<usize>], index: usize, defaultValue: usize) -> usize {
    values
        .get(index)
        .and_then(|value| *value)
        .unwrap_or(defaultValue)
}


#[cfg(test)]
mod command_completion_prompt_tests {
    use super::{buildCommandCompletionLine, findCommandCompletion};

    fn marker(cwd: &str, code: i32) -> Vec<u8> {
        use base64::Engine;
        format!("\x1b]133;OperitPrompt={}:{code}\x07",
            base64::engine::general_purpose::STANDARD.encode(cwd.as_bytes())).into_bytes()
    }

    fn completion_output(raw: &[u8], nonce: &str) -> Vec<u8> {
        match findCommandCompletion(raw, nonce) {
            Some(m) => raw[..m.outputEnd].to_vec(),
            None => Vec::new(),
        }
    }

    #[test]
    fn delayed_initial_prompt_before_or_after_echo_is_ignored() {
        let nonce = "a1b2c3d4";
        let line = buildCommandCompletionLine("git status", nonce);

        // Case 1: initial marker arrives after buffer clear, before echo.
        let mut raw = marker("/root", 0);
        raw.extend_from_slice(format!("\r\n$ {line}\r\n").as_bytes());
        assert_eq!(findCommandCompletion(&raw, nonce).map(|m| m.exitCode), None);

        // Case 2 (hardest race): echo arrives first, THEN delayed initial prompt marker arrives
        // before command finishes -> must NOT complete (review round4 BF1).
        let mut raw2 = format!("$ {line}\r\n").into_bytes();
        let delayed_initial = marker("/root", 0);
        raw2.extend_from_slice(&delayed_initial);
        assert_eq!(findCommandCompletion(&raw2, nonce).map(|m| m.exitCode), None);

        // Real command finishes -> sentinel + real prompt marker.
        let mut tail = b"\nreal-output\r\n\n__OPERIT_DONE_a1b2c3d4__7\r\n".to_vec();
        let prompt2 = marker("/repo", 0);
        tail.extend_from_slice(&prompt2);
        let prefix_len = raw.len();
        raw.extend_from_slice(&tail);
        let found = findCommandCompletion(&raw, nonce).expect("completion found");
        assert_eq!(found.exitCode, 7);
        assert_eq!(found.promptMarkerStart, prefix_len + b"\nreal-output\r\n\n__OPERIT_DONE_a1b2c3d4__7\r\n".len());
        assert_eq!(&raw[..found.outputEnd], &raw[..prefix_len + b"\nreal-output".len()]);
        let _ = delayed_initial;
    }

    #[test]
    fn echoed_submission_line_alone_never_triggers_completion() {
        // Echo of the input line contains `__OPERIT_%s_%s__%s` (not the assembled token),
        // even when wrapped with CR/LF and PS2 or plain column wrapping.
        let line = buildCommandCompletionLine("ls -la", "deadbeef");
        let mut raw = format!("root@phone:~# {line}\r\n").into_bytes();
        raw.extend_from_slice(&marker("/root", 0));
        assert_eq!(findCommandCompletion(&raw, "deadbeef").map(|m| m.exitCode), None);
        // User even prints a fake token without newline-terminated digits -> still ignored.
        raw.extend_from_slice(b"\r\n__OPERIT_DONE_deadbeef__not-a-number\r\n");
        assert_eq!(findCommandCompletion(&raw, "deadbeef").map(|m| m.exitCode), None);
    }

    #[test]
    fn long_multiline_and_wrapped_echo_never_break_completion() {
        let long_cmd = format!("python3 -c \"{}\"", "x".repeat(200));
        let line = buildCommandCompletionLine(&long_cmd, "cafe0123");
        assert_eq!(line.matches('\n').count(), 0, "eval submission is a single shell line");
        let mut raw = marker("/root", 0);
        // Simulate 80-col wrapping of echo with CR/LF (no PS2) and PS2 pieces.
        let lb = line.as_bytes();
        let mut i = 0;
        while i < lb.len() {
            let end = (i + 40).min(lb.len());
            raw.extend_from_slice(&lb[i..end]);
            i = end;
            if i < lb.len() {
                raw.extend_from_slice(b"\r\n");
            }
        }
        raw.extend_from_slice(b"\r\n");
        assert_eq!(findCommandCompletion(&raw, "cafe0123").map(|m| m.exitCode), None);
        raw.extend_from_slice(b"\r\n__OPERIT_DONE_cafe0123__0\r\n");
        let completion_marker_start = raw.len();
        raw.extend_from_slice(&marker("/repo/sub", 0));
        let found = findCommandCompletion(&raw, "cafe0123").unwrap();
        assert_eq!(found.exitCode, 0);
        assert_eq!(found.promptMarkerStart, completion_marker_start);
        assert_eq!(completion_output(&raw, "cafe0123"), raw[..found.outputEnd].to_vec());
    }

    #[test]
    fn partial_sentinel_waits_for_complete_digits_and_newline() {
        let nonce = "1234abcd";
        let mut raw = b"out\r\n\n__OPERIT_DONE_1234abcd__1".to_vec();
        // Ends right after digits with no newline: might still be "12" -> pending.
        assert!(findCommandCompletion(&raw, nonce).is_none());
        raw.extend_from_slice(b"2\r\n");
        assert!(findCommandCompletion(&raw, nonce).is_none(), "sentinel without following prompt still pending");
        raw.extend_from_slice(&marker("/root", 12));
        assert_eq!(findCommandCompletion(&raw, nonce).map(|m| m.exitCode), Some(12));
    }

    #[test]
    fn completion_survives_front_buffer_trimming() {
        let nonce = "9999ffff";
        let mut raw = vec![b'x'; 64 * 1024];
        raw.extend_from_slice(b"\n__OPERIT_DONE_9999ffff__0\r\n");
        raw.extend_from_slice(&marker("/repo", 0));
        let drained = 65536;
        raw.drain(..drained);
        let found = findCommandCompletion(&raw, nonce).expect("stateless scan works after trim");
        assert_eq!(found.exitCode, 0);
    }

    #[test]
    fn malformed_or_other_session_token_is_ignored() {
        let mut raw = b"\n__OPERIT_DONE_aaaaaaaa__0\r\n".to_vec();
        raw.extend_from_slice(&marker("/root", 0));
        assert!(findCommandCompletion(&raw, "bbbbbbbb").is_none(), "other invocation nonce ignored");
        assert!(findCommandCompletion(&raw, "").is_none(), "empty nonce rejected");
        assert!(findCommandCompletion(&raw, "bad!nonce").is_none(), "non-hex nonce rejected");
    }

    #[test]
    fn malformed_prefix_does_not_swallow_following_valid_marker() {
        let mut raw = b"\n__OPERIT_DONE_abcd1234__0\r\n\x1b]133;OperitPrompt=BROKEN".to_vec();
        assert!(findCommandCompletion(&raw, "abcd1234").is_none());
        raw.extend_from_slice(&marker("/root", 0));
        assert_eq!(findCommandCompletion(&raw, "abcd1234").map(|m| m.exitCode), Some(0));
    }

    #[test]
    fn quote_with_single_quotes_is_shell_safe() {
        let line = buildCommandCompletionLine("echo '3abc'", "abcd1234");
        assert!(line.starts_with("eval 'echo '"));
        assert!(line.contains("3abc"));
        assert!(!line.contains("__OPERIT_DONE_abcd1234__"));
    }
}
