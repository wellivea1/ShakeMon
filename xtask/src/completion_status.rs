use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::Path,
};

use serde::Serialize;

use crate::TaskError;

const CONTRACT_PATH: &str = "internal/implementation/software-completion-matrix.md";
const CONTRACT_SCHEMA: &str = "eew.software-completion-contract/1";
const OUTPUT_SCHEMA: &str = "eew.software-completion-status/1";
const SOFTWARE_COMPLETE_STATUS: &str =
    "Software-complete \u{2014} operational qualification pending";
const EXTERNALLY_BLOCKED_STATUS: &str = "Externally blocked \u{2014} not complete";
const CONTINUATION_STATUS: &str = "Checkpoint \u{2014} continuation required";

pub(crate) fn run(
    root: &Path,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<(), TaskError> {
    let json = match (arguments.next(), arguments.next()) {
        (None, None) => false,
        (Some(flag), None) if flag == OsStr::new("--json") => true,
        _ => {
            return Err(TaskError::Completion(
                "usage: cargo xtask completion-status [--json]".to_owned(),
            ));
        }
    };
    let contract_path = root.join(CONTRACT_PATH);
    let contract = fs::read_to_string(&contract_path).map_err(|source| {
        TaskError::Completion(format!(
            "could not read completion contract {}: {source}",
            contract_path.display()
        ))
    })?;
    let report = parse_contract(&contract);
    if json {
        write_json(&report)?;
    } else {
        write_human(&report)?;
    }
    if report.software_complete {
        Ok(())
    } else {
        Err(TaskError::CompletionIncomplete)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RowState {
    Implemented,
    Partial,
    NotImplemented,
    ExternallyBlocked,
    Superseded,
    Invalid,
}

impl RowState {
    fn parse(value: &str) -> Self {
        match value {
            "implemented" => Self::Implemented,
            "partial" => Self::Partial,
            "not_implemented" => Self::NotImplemented,
            "externally_blocked" => Self::ExternallyBlocked,
            "superseded" => Self::Superseded,
            _ => Self::Invalid,
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct Counts {
    total_rows: usize,
    required_rows: usize,
    implemented: usize,
    partial: usize,
    not_implemented: usize,
    externally_blocked: usize,
    superseded: usize,
    invalid_or_stale: usize,
}

impl Counts {
    fn record(&mut self, state: RowState) {
        self.total_rows += 1;
        match state {
            RowState::Implemented => self.implemented += 1,
            RowState::Partial => self.partial += 1,
            RowState::NotImplemented => self.not_implemented += 1,
            RowState::ExternallyBlocked => self.externally_blocked += 1,
            RowState::Superseded => self.superseded += 1,
            RowState::Invalid => self.invalid_or_stale += 1,
        }
        self.required_rows = self.total_rows.saturating_sub(self.superseded);
    }
}

#[derive(Clone, Debug, Default, Serialize)]
struct AreaSummary {
    area: String,
    #[serde(flatten)]
    counts: Counts,
}

#[derive(Clone, Debug, Serialize)]
struct CompletionReport {
    schema_version: &'static str,
    contract_schema: String,
    contract_path: &'static str,
    status_date: Option<String>,
    terminal_status: &'static str,
    software_complete: bool,
    operationally_qualified: bool,
    counts: Counts,
    areas: Vec<AreaSummary>,
    implemented_rows: Vec<String>,
    partial_rows: Vec<String>,
    not_implemented_rows: Vec<String>,
    externally_blocked_rows: Vec<String>,
    superseded_rows: Vec<String>,
    invalid_or_stale: Vec<String>,
    reasons: Vec<String>,
}

#[derive(Default)]
struct ContractMetadata {
    schema: Option<String>,
    expected_rows: Option<usize>,
    operationally_qualified: Option<bool>,
    status_date: Option<String>,
}

fn parse_contract(contract: &str) -> CompletionReport {
    let mut metadata = ContractMetadata::default();
    let mut issues = Vec::new();
    let mut current_area = String::new();
    let mut identifiers = BTreeSet::new();
    let mut counts = Counts::default();
    let mut areas = BTreeMap::<String, Counts>::new();
    let mut implemented_rows = Vec::new();
    let mut partial_rows = Vec::new();
    let mut not_implemented_rows = Vec::new();
    let mut externally_blocked_rows = Vec::new();
    let mut superseded_rows = Vec::new();

    for (line_index, line) in contract.lines().enumerate() {
        let line_number = line_index + 1;
        if let Some(value) = line.strip_prefix("Status date: ") {
            set_once(
                &mut metadata.status_date,
                value.trim_end_matches('.').to_owned(),
                "status date",
                line_number,
                &mut issues,
            );
        }
        if let Some(value) = backtick_value(line, "Completion contract schema: ") {
            set_once(
                &mut metadata.schema,
                value.to_owned(),
                "contract schema",
                line_number,
                &mut issues,
            );
        }
        if let Some(value) = backtick_value(line, "Expected matrix rows: ") {
            match value.parse::<usize>() {
                Ok(parsed) => set_once(
                    &mut metadata.expected_rows,
                    parsed,
                    "expected row count",
                    line_number,
                    &mut issues,
                ),
                Err(source) => issues.push(format!(
                    "line {line_number}: invalid expected row count `{value}`: {source}"
                )),
            }
        }
        if let Some(value) = backtick_value(line, "Operationally qualified: ") {
            let parsed = match value {
                "true" => Some(true),
                "false" => Some(false),
                _ => None,
            };
            if let Some(parsed) = parsed {
                set_once(
                    &mut metadata.operationally_qualified,
                    parsed,
                    "operational qualification",
                    line_number,
                    &mut issues,
                );
            } else {
                issues.push(format!(
                    "line {line_number}: operational qualification must be `true` or `false`"
                ));
            }
        }
        if let Some(area) = line.strip_prefix("## ") {
            current_area = area.trim().to_owned();
        }
        if !line.starts_with("| SC-") {
            continue;
        }

        let columns: Vec<&str> = line.split('|').map(str::trim).collect();
        if columns.len() != 6 || !columns[0].is_empty() || !columns[5].is_empty() {
            counts.record(RowState::Invalid);
            issues.push(format!(
                "line {line_number}: malformed completion-matrix row"
            ));
            continue;
        }
        let identifier = columns[1];
        let state_text = columns[3];
        let mut state = RowState::parse(state_text);
        if !valid_identifier(identifier) {
            state = RowState::Invalid;
            issues.push(format!(
                "line {line_number}: invalid completion row identifier `{identifier}`"
            ));
        }
        if !identifiers.insert(identifier.to_owned()) {
            state = RowState::Invalid;
            issues.push(format!(
                "line {line_number}: duplicate completion row identifier `{identifier}`"
            ));
        }
        if current_area.is_empty() {
            state = RowState::Invalid;
            issues.push(format!(
                "line {line_number}: completion row `{identifier}` has no area heading"
            ));
        }
        if state == RowState::Invalid
            && !matches!(
                state_text,
                "implemented" | "partial" | "not_implemented" | "externally_blocked" | "superseded"
            )
        {
            issues.push(format!(
                "line {line_number}: row `{identifier}` has invalid or stale state `{state_text}`"
            ));
        }

        counts.record(state);
        let area_counts = areas.entry(current_area.clone()).or_default();
        area_counts.record(state);
        match state {
            RowState::Implemented => implemented_rows.push(identifier.to_owned()),
            RowState::Partial => partial_rows.push(identifier.to_owned()),
            RowState::NotImplemented => not_implemented_rows.push(identifier.to_owned()),
            RowState::ExternallyBlocked => externally_blocked_rows.push(identifier.to_owned()),
            RowState::Superseded => superseded_rows.push(identifier.to_owned()),
            RowState::Invalid => {}
        }
    }

    if metadata.status_date.is_none() {
        issues.push("missing `Status date` metadata".to_owned());
    }
    let contract_schema = metadata.schema.unwrap_or_default();
    if contract_schema != CONTRACT_SCHEMA {
        issues.push(format!(
            "completion contract schema must be `{CONTRACT_SCHEMA}`, found `{contract_schema}`"
        ));
    }
    match metadata.expected_rows {
        Some(expected) if expected != counts.total_rows => issues.push(format!(
            "completion contract declares {expected} rows but contains {}",
            counts.total_rows
        )),
        Some(_) => {}
        None => issues.push("missing `Expected matrix rows` metadata".to_owned()),
    }
    let operationally_qualified = metadata.operationally_qualified.unwrap_or(false);
    if metadata.operationally_qualified.is_none() {
        issues.push("missing `Operationally qualified` metadata".to_owned());
    }
    if counts.total_rows == 0 {
        issues.push("completion contract contains no matrix rows".to_owned());
    }
    if operationally_qualified
        && (counts.partial > 0
            || counts.not_implemented > 0
            || counts.externally_blocked > 0
            || counts.invalid_or_stale > 0)
    {
        issues.push(
            "operational qualification cannot be true while required software rows are incomplete"
                .to_owned(),
        );
    }

    counts.invalid_or_stale = counts.invalid_or_stale.max(issues.len());
    let software_complete = counts.required_rows > 0
        && counts.implemented == counts.required_rows
        && counts.invalid_or_stale == 0;
    let terminal_status = if software_complete {
        SOFTWARE_COMPLETE_STATUS
    } else if counts.externally_blocked > 0
        && counts.partial == 0
        && counts.not_implemented == 0
        && counts.invalid_or_stale == 0
    {
        EXTERNALLY_BLOCKED_STATUS
    } else {
        CONTINUATION_STATUS
    };

    let mut reasons = Vec::new();
    if counts.partial > 0 {
        reasons.push(format!("{} required row(s) are partial", counts.partial));
    }
    if counts.not_implemented > 0 {
        reasons.push(format!(
            "{} required row(s) are not implemented",
            counts.not_implemented
        ));
    }
    if counts.externally_blocked > 0 {
        reasons.push(format!(
            "{} required row(s) are externally blocked",
            counts.externally_blocked
        ));
    }
    if counts.invalid_or_stale > 0 {
        reasons.push(format!(
            "{} invalid or stale contract issue(s) must be corrected",
            counts.invalid_or_stale
        ));
    }
    if software_complete && !operationally_qualified {
        reasons.push(
            "software rows are complete, but operational qualification remains a separate external gate"
                .to_owned(),
        );
    }

    let area_summaries = areas
        .into_iter()
        .map(|(area, area_counts)| AreaSummary {
            area,
            counts: area_counts,
        })
        .collect();
    CompletionReport {
        schema_version: OUTPUT_SCHEMA,
        contract_schema,
        contract_path: CONTRACT_PATH,
        status_date: metadata.status_date,
        terminal_status,
        software_complete,
        operationally_qualified,
        counts,
        areas: area_summaries,
        implemented_rows,
        partial_rows,
        not_implemented_rows,
        externally_blocked_rows,
        superseded_rows,
        invalid_or_stale: issues,
        reasons,
    }
}

fn set_once<T>(
    destination: &mut Option<T>,
    value: T,
    name: &str,
    line_number: usize,
    issues: &mut Vec<String>,
) {
    if destination.is_some() {
        issues.push(format!("line {line_number}: duplicate {name} metadata"));
    } else {
        *destination = Some(value);
    }
}

fn backtick_value<'a>(line: &'a str, prefix: &str) -> Option<&'a str> {
    line.strip_prefix(prefix)?
        .strip_prefix('`')?
        .strip_suffix('`')
}

fn valid_identifier(identifier: &str) -> bool {
    let mut parts = identifier.split('-');
    matches!(parts.next(), Some("SC"))
        && matches!(
            parts.next(),
            Some(area)
                if area.len() == 2 && area.bytes().all(|byte| byte.is_ascii_uppercase())
        )
        && matches!(
            parts.next(),
            Some(number)
                if number.len() == 2 && number.bytes().all(|byte| byte.is_ascii_digit())
        )
        && parts.next().is_none()
}

fn write_json(report: &CompletionReport) -> Result<(), TaskError> {
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, report).map_err(|source| {
        TaskError::Completion(format!("could not encode completion status JSON: {source}"))
    })?;
    writeln!(output).map_err(|source| {
        TaskError::Completion(format!("could not write completion status: {source}"))
    })
}

fn write_human(report: &CompletionReport) -> Result<(), TaskError> {
    let mut output = io::stdout().lock();
    writeln!(output, "{}", report.terminal_status)
        .and_then(|()| writeln!(output, "Contract: {}", report.contract_path))
        .and_then(|()| {
            writeln!(
                output,
                "Rows: {} total, {} required; {} implemented, {} partial, {} not implemented, {} externally blocked, {} superseded, {} invalid/stale",
                report.counts.total_rows,
                report.counts.required_rows,
                report.counts.implemented,
                report.counts.partial,
                report.counts.not_implemented,
                report.counts.externally_blocked,
                report.counts.superseded,
                report.counts.invalid_or_stale
            )
        })
        .and_then(|()| {
            writeln!(
                output,
                "Operationally qualified: {}",
                report.operationally_qualified
            )
        })
        .map_err(|source| {
            TaskError::Completion(format!("could not write completion status: {source}"))
        })?;
    if !report.reasons.is_empty() {
        writeln!(output, "Reasons:").map_err(|source| {
            TaskError::Completion(format!("could not write completion status: {source}"))
        })?;
        for reason in &report.reasons {
            writeln!(output, "- {reason}").map_err(|source| {
                TaskError::Completion(format!("could not write completion status: {source}"))
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        CONTINUATION_STATUS, EXTERNALLY_BLOCKED_STATUS, SOFTWARE_COMPLETE_STATUS, parse_contract,
    };

    fn contract(first_state: &str, second_state: &str, operational: bool) -> String {
        format!(
            "# Software-completion matrix\n\nStatus date: 2026-08-13.\n\nCompletion contract schema: `eew.software-completion-contract/1`\n\nExpected matrix rows: `2`\n\nOperationally qualified: `{operational}`\n\n## Area\n\n| ID | Criterion | State | Evidence |\n|---|---|---|---|\n| SC-AA-01 | First | {first_state} | Evidence. |\n| SC-AA-02 | Second | {second_state} | Evidence. |\n"
        )
    }

    #[test]
    fn incomplete_rows_require_continuation() {
        let report = parse_contract(&contract("implemented", "not_implemented", false));
        assert!(!report.software_complete);
        assert_eq!(report.terminal_status, CONTINUATION_STATUS);
        assert_eq!(report.counts.implemented, 1);
        assert_eq!(report.counts.not_implemented, 1);
        assert!(report.invalid_or_stale.is_empty());
    }

    #[test]
    fn all_required_rows_complete_without_claiming_qualification() {
        let report = parse_contract(&contract("implemented", "implemented", false));
        assert!(report.software_complete);
        assert!(!report.operationally_qualified);
        assert_eq!(report.terminal_status, SOFTWARE_COMPLETE_STATUS);
    }

    #[test]
    fn only_external_rows_produce_external_block_status() {
        let report = parse_contract(&contract("externally_blocked", "externally_blocked", false));
        assert!(!report.software_complete);
        assert_eq!(report.terminal_status, EXTERNALLY_BLOCKED_STATUS);
    }

    #[test]
    fn prose_state_is_reported_as_invalid_and_stale() {
        let report = parse_contract(&contract("met for groundwork", "implemented", false));
        assert!(!report.software_complete);
        assert_eq!(report.counts.invalid_or_stale, 1);
        assert!(
            report
                .invalid_or_stale
                .iter()
                .any(|issue| issue.contains("met for groundwork"))
        );
    }

    #[test]
    fn deleted_row_is_detected_by_expected_count() {
        let source = contract("implemented", "implemented", false)
            .replace("| SC-AA-02 | Second | implemented | Evidence. |\n", "");
        let report = parse_contract(&source);
        assert!(!report.software_complete);
        assert!(
            report
                .invalid_or_stale
                .iter()
                .any(|issue| issue.contains("declares 2 rows but contains 1"))
        );
    }
}
