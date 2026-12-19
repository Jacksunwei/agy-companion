use std::fmt::Write as _;

use crate::CliError;

use super::DoctorReport;

pub(super) fn format_checked_age(checked_at_ms: Option<u64>, now_ms: u64) -> String {
    let Some(ts) = checked_at_ms else {
        return "not checked yet".to_string();
    };
    if ts > now_ms {
        return "checked just now".to_string();
    }
    let elapsed_secs = now_ms.saturating_sub(ts) / 1_000;
    if elapsed_secs < 60 {
        "checked <1m ago".to_string()
    } else if elapsed_secs < 3_600 {
        format!("checked {}m ago", elapsed_secs / 60)
    } else if elapsed_secs < 86_400 {
        format!("checked {}h ago", elapsed_secs / 3_600)
    } else {
        format!("checked {}d ago", elapsed_secs / 86_400)
    }
}

pub fn format_doctor_json(report: &DoctorReport) -> Result<String, CliError> {
    let pretty = serde_json::to_string_pretty(report)
        .map_err(|err| CliError::Serialization(err.to_string()))?;
    Ok(format!("{pretty}\n"))
}

pub fn format_doctor_human(report: &DoctorReport) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "agy-companion doctor (v{}, protocol v{})",
        report.binary_version, report.expected_protocol_version
    );
    let _ = writeln!(out, "Config path: {}", report.config_path);
    let _ = writeln!(out, "Proxy target: http://127.0.0.1:{}", report.target_port);
    for check in &report.checks {
        let _ = writeln!(
            out,
            "[{}] {}: {}",
            check.status.tag(),
            check.name,
            check.message
        );
    }
    let _ = writeln!(out, "Result: {}", if report.ok { "OK" } else { "FAILED" });
    out
}
