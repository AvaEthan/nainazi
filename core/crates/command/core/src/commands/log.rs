use crate::output::CoreCommandOutput;
use operit_util::AppLogger::{AppLogger, ASSERT, INFO, VERBOSE};

/// Runs log inspection and maintenance commands.
pub fn run_log_command(args: &[String], output: &mut CoreCommandOutput) -> Result<(), String> {
    if args.is_empty() {
        print_log_usage(output);
        return Ok(());
    }

    match args[0].as_str() {
        "show" => {
            let text = AppLogger::text()?;
            output.push_stdout(&text);
            output.setJsonStdout(serde_json::json!({"log": text}));
            Ok(())
        }
        "package" => {
            let text = AppLogger::package_text()?;
            output.push_stdout(&text);
            output.setJsonStdout(serde_json::json!({"packageLog": text}));
            Ok(())
        }
        "path" => {
            let log = AppLogger::get_log_file_path()?;
            let packageLog = AppLogger::get_package_log_file_path()?;
            output.push_stdout_line(format!("Log file: {log}"));
            output.push_stdout_line(format!("Package log file: {packageLog}"));
            output.setJsonStdout(serde_json::json!({
                "log": log,
                "packageLog": packageLog,
            }));
            Ok(())
        }
        "clear" => {
            AppLogger::reset_log_file();
            output.push_stdout_line("Logs cleared.");
            output.setJsonStdout(serde_json::json!({"cleared": true}));
            Ok(())
        }
        "level" => run_log_level_command(&args[1..], output),
        _ => {
            print_log_usage(output);
            Ok(())
        }
    }
}

/// Reads or updates the runtime file log threshold without restarting Core.
fn run_log_level_command(args: &[String], output: &mut CoreCommandOutput) -> Result<(), String> {
    if let Some(value) = args.first() {
        if args.len() > 1 {
            return Err("usage: operit2 log level [verbose|info|<2-7>]".to_string());
        }
        let parsed = match value.trim().to_ascii_lowercase().as_str() {
            "verbose" | "full" => VERBOSE,
            "info" | "default" => INFO,
            _ => {
                let n: i32 = value
                    .trim()
                    .parse()
                    .map_err(|_| format!("invalid log level '{value}': expected verbose|info|{VERBOSE}-{ASSERT}"))?;
                if !(VERBOSE..=ASSERT).contains(&n) {
                    return Err(format!("log level must be between {VERBOSE} and {ASSERT}"));
                }
                n
            }
        };
        AppLogger::set_file_min_level(parsed)?;
    }
    let level = AppLogger::file_min_level();
    let doc = serde_json::json!({
        "level": level,
        "verbose": level == VERBOSE,
    });
    output.push_stdout_line(doc.to_string());
    output.setJsonStdout(doc);
    Ok(())
}

/// Prints log command usage.
fn print_log_usage(output: &mut CoreCommandOutput) {
    let lines = vec!["operit2 log <show|package|path|clear|level [verbose|info]>"];
    for line in &lines {
        output.push_stdout_line(line);
    }
    output.setJsonStdout(serde_json::json!({"usage": lines}));
}

#[cfg(test)]
mod tests {
    use super::*;
    use operit_util::AppLogger::{INFO, VERBOSE, WARN};
    use serde_json::Value;
    use std::sync::{Mutex, OnceLock};

    fn level_test_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    #[test]
    fn log_level_command_get_set_and_reject_invalid_without_mutating() {
        let _guard = level_test_lock().lock().unwrap_or_else(|e| e.into_inner());
        let original = AppLogger::file_min_level();

        // 1. get default/existing level
        let mut out = CoreCommandOutput::new();
        assert!(run_log_command(&["level".into()], &mut out).is_ok());
        let doc: Value = serde_json::from_str(&out.stdout).expect("log level get must write JSON stdout");
        assert_eq!(doc["level"].as_i64().unwrap(), AppLogger::file_min_level() as i64);

        // 2. set verbose
        let mut out_v = CoreCommandOutput::new();
        assert!(run_log_command(&["level".into(), "verbose".into()], &mut out_v).is_ok());
        assert_eq!(AppLogger::file_min_level(), VERBOSE);
        let doc_v: Value = serde_json::from_str(&out_v.stdout).unwrap();
        assert_eq!(doc_v["level"].as_i64().unwrap(), VERBOSE as i64);
        assert_eq!(doc_v["verbose"].as_bool().unwrap(), true);

        // 3. invalid input must return Err and NOT mutate level
        let err1 = run_log_command(&["level".into(), "bogus".into()], &mut CoreCommandOutput::new());
        assert!(err1.is_err(), "invalid level token must fail, got Ok");
        let err2 = run_log_command(&["level".into(), "99".into()], &mut CoreCommandOutput::new());
        assert!(err2.is_err(), "out-of-range level must fail, got Ok");
        assert_eq!(AppLogger::file_min_level(), VERBOSE, "failed set must not mutate level");

        // 4. restore info
        let mut out_i = CoreCommandOutput::new();
        assert!(run_log_command(&["level".into(), "info".into()], &mut out_i).is_ok());
        assert_eq!(AppLogger::file_min_level(), INFO);
        let doc_i: Value = serde_json::from_str(&out_i.stdout).unwrap();
        assert_eq!(doc_i["verbose"].as_bool().unwrap(), false);

        // 5. numeric levels within [VERBOSE, WARN] accepted
        assert!(run_log_command(&["level".into(), WARN.to_string()], &mut CoreCommandOutput::new()).is_ok());
        assert_eq!(AppLogger::file_min_level(), WARN);

        AppLogger::set_file_min_level(original).unwrap();
    }
}
