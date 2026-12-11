//! The table of the History: one line per archived task, in columns.
//!
//! ```text
//! NAR-9   Fix the reports    fix-bug   completed   2026-11-10 09:00   2026-11-12 12:00   total $1.20 · ✨ $1.20
//! ```
//!
//! The columns are ticket, name, workflow, outcome, start, end and cost. When
//! the row does not fit, they drop in a fixed order ([`LEVELS`]): the cost
//! loses its split, then its tokens, then the start date goes, then the
//! workflow, then the outcome. Ticket, name and end always stay; the name is
//! cut as the last resort.
//!
//! The whole list is laid out at once ([`layout`]), so every row has the same
//! columns, each as wide as its widest cell (a ticket and a workflow up to a
//! cap), and the columns do not move as the list scrolls.

use chrono::{DateTime, Local, Utc};
use ratatui::style::Style;
use ratatui::text::{Line, Span};

use crate::controller_protocol::{
    TaskOutcomeKind, TaskOutcomeView, TaskSummary, TerminalStatusView,
};
use crate::task_usage_text::{cost_cell, CostForm};

use super::super::style::{Role, Styles};
use super::detail::{cells, fit_cells};
use super::list::title_of;

/// The gap between two columns.
const COLUMN_GAP: usize = 2;

/// The widest a ticket or a workflow column gets; a longer cell is cut.
const TICKET_MAX: usize = 16;
const WORKFLOW_MAX: usize = 24;
const OUTCOME_MAX: usize = 20;

/// The width of `2026-11-10 09:00`.
const DATE_WIDTH: usize = 16;

/// The least the name gets before a column drops.
const NAME_MIN: usize = 12;

/// How much of the row a layout shows; tried in this order, the first that
/// leaves the name its least width wins.
const LEVELS: [Level; 6] = [
    Level::new(CostForm::Full, true, true, true),
    Level::new(CostForm::Total, true, true, true),
    Level::new(CostForm::Money, true, true, true),
    Level::new(CostForm::Money, false, true, true),
    Level::new(CostForm::Money, false, false, true),
    Level::new(CostForm::Money, false, false, false),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Level {
    cost: CostForm,
    start: bool,
    workflow: bool,
    outcome: bool,
}

impl Level {
    const fn new(cost: CostForm, start: bool, workflow: bool, outcome: bool) -> Self {
        Self {
            cost,
            start,
            workflow,
            outcome,
        }
    }
}

/// The cells of one archived task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryRow {
    /// Empty when the task has no ticket.
    pub ticket: String,
    pub name: String,
    pub workflow: String,
    /// How the task ended ([`outcome_label`]).
    pub outcome: String,
    pub start: String,
    pub end: String,
    /// The cost cell in each form, widest first ([`CostForm`]).
    pub cost: [String; 3],
}

impl HistoryRow {
    /// The row of `task`: its dates in local time, and its cost as the server
    /// worked it out, `—` where the server did not.
    pub fn of(task: &TaskSummary) -> Self {
        let usage = task
            .archived_run
            .as_ref()
            .and_then(|run| run.usage.as_ref());
        Self {
            ticket: task.ticket.clone().unwrap_or_default(),
            name: title_of(task),
            workflow: task.workflow_id.clone(),
            outcome: outcome_label(
                task.archived_run
                    .as_ref()
                    .and_then(|run| run.outcome.as_ref()),
            ),
            start: stamp(task.created_at),
            end: ended_of(task).map_or_else(String::new, stamp),
            cost: [CostForm::Full, CostForm::Total, CostForm::Money]
                .map(|form| cost_cell(usage, form)),
        }
    }

    fn cost(&self, form: CostForm) -> &str {
        match form {
            CostForm::Full => &self.cost[0],
            CostForm::Total => &self.cost[1],
            CostForm::Money => &self.cost[2],
        }
    }
}

/// The outcome cell: the status of the terminal state the task ended in,
/// `ended` for a terminal state without a declared status, `stopped`,
/// `error`, `in <state>` (`unfinished` without a state) for a task archived
/// before it ended, and `unknown` when the server recorded none or sent one
/// this client does not know.
pub fn outcome_label(outcome: Option<&TaskOutcomeView>) -> String {
    let Some(outcome) = outcome else {
        return "unknown".to_string();
    };
    let text = match (outcome.kind, outcome.status, outcome.state.as_deref()) {
        (TaskOutcomeKind::Terminal, Some(TerminalStatusView::Completed), _) => "completed",
        (TaskOutcomeKind::Terminal, Some(TerminalStatusView::Failed), _) => "failed",
        (TaskOutcomeKind::Terminal, Some(TerminalStatusView::Cancelled), _) => "cancelled",
        (TaskOutcomeKind::Stopped, _, _) => "stopped",
        (TaskOutcomeKind::Error, _, _) => "error",
        (TaskOutcomeKind::Terminal, None, _) => "ended",
        (TaskOutcomeKind::Unfinished, _, Some(state)) => return format!("in {state}"),
        (TaskOutcomeKind::Unfinished, _, None) => "unfinished",
        _ => "unknown",
    };
    text.to_string()
}

/// When the workflow of an archived task ended: the end of its last step, else
/// the moment the archive finished, else the moment it was requested.
pub fn ended_of(task: &TaskSummary) -> Option<DateTime<Utc>> {
    task.archived_run
        .as_ref()
        .and_then(|run| run.ended_at)
        .or_else(|| {
            task.archive
                .as_ref()
                .map(|archive| archive.completed_at.unwrap_or(archive.requested_at))
        })
}

/// `2026-11-10 09:00`, in local time.
pub fn stamp(at: DateTime<Utc>) -> String {
    at.with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

/// The widths of the columns, 0 for one that dropped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub ticket: usize,
    pub name: usize,
    pub workflow: usize,
    pub outcome: usize,
    pub start: usize,
    pub end: usize,
    pub cost: usize,
    pub form: CostForm,
}

/// The layout of `rows` in `width` cells.
pub fn layout(rows: &[HistoryRow], width: usize) -> Layout {
    let widest = |cell: fn(&HistoryRow) -> &str, cap: usize| {
        rows.iter()
            .map(|row| cells(cell(row)))
            .max()
            .unwrap_or(0)
            .min(cap)
    };
    let ticket = widest(|row| &row.ticket, TICKET_MAX);
    let workflow = widest(|row| &row.workflow, WORKFLOW_MAX);
    let outcome = widest(|row| &row.outcome, OUTCOME_MAX);
    let name = widest(|row| &row.name, usize::MAX);
    let at = |level: Level| {
        let columns = [
            ticket,
            name,
            if level.workflow { workflow } else { 0 },
            if level.outcome { outcome } else { 0 },
            if level.start { DATE_WIDTH } else { 0 },
            DATE_WIDTH,
            rows.iter()
                .map(|row| cells(row.cost(level.cost)))
                .max()
                .unwrap_or(0),
        ];
        (level, columns)
    };
    let gaps = |columns: &[usize; 7]| {
        columns
            .iter()
            .filter(|width| **width > 0)
            .count()
            .saturating_sub(1)
            * COLUMN_GAP
    };
    let fitted = |(level, columns): (Level, [usize; 7])| {
        let others: usize = columns.iter().sum::<usize>() - columns[1];
        let room = width.saturating_sub(others + gaps(&columns));
        (level, columns, room)
    };
    let chosen = LEVELS
        .iter()
        .map(|level| fitted(at(*level)))
        .find(|(_, columns, room)| *room >= columns[1].min(NAME_MIN))
        .unwrap_or_else(|| fitted(at(LEVELS[LEVELS.len() - 1])));
    let (level, columns, room) = chosen;
    Layout {
        ticket: columns[0],
        name: columns[1].min(room),
        workflow: columns[2],
        outcome: columns[3],
        start: columns[4],
        end: columns[5],
        cost: columns[6],
        form: level.cost,
    }
}

/// The line of `row`: each cell cut to its column and padded to it, the last
/// one not, so that a line has no trailing space.
pub fn line(row: &HistoryRow, layout: &Layout, styles: &Styles, stale: bool) -> Line<'static> {
    let role = |role: Role| styles.of(if stale { Role::Done } else { role });
    let columns: [(&str, usize, Style); 7] = [
        (&row.ticket, layout.ticket, role(Role::Calm)),
        (&row.name, layout.name, role(Role::Calm)),
        (&row.workflow, layout.workflow, role(Role::Done)),
        (&row.outcome, layout.outcome, role(Role::Done)),
        (&row.start, layout.start, role(Role::Done)),
        (&row.end, layout.end, role(Role::Done)),
        (row.cost(layout.form), layout.cost, role(Role::Done)),
    ];
    let shown: Vec<_> = columns.iter().filter(|(_, width, _)| *width > 0).collect();
    let mut spans = Vec::new();
    for (index, (text, width, style)) in shown.iter().enumerate() {
        let cut = fit_cells(text, *width);
        if index + 1 == shown.len() {
            spans.push(Span::styled(cut, *style));
        } else {
            let pad = width.saturating_sub(cells(&cut));
            spans.push(Span::styled(format!("{cut}{}", " ".repeat(pad)), *style));
            spans.push(Span::raw(" ".repeat(COLUMN_GAP)));
        }
    }
    Line::from(spans)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(ticket: &str, name: &str) -> HistoryRow {
        HistoryRow {
            ticket: ticket.to_string(),
            name: name.to_string(),
            workflow: "fix-bug".to_string(),
            outcome: "completed".to_string(),
            start: "2026-11-10 09:00".to_string(),
            end: "2026-11-12 12:00".to_string(),
            cost: [
                "total $68.30 · ✨ $34.15 ↑304 ↓72k (👥 2 $12.00 ↑100 ↓20k) · ⚡ $34.15 ↑304 ↓72k"
                    .to_string(),
                "$68.30 ↑608 ↓144k".to_string(),
                "$68.30".to_string(),
            ],
        }
    }

    /// The columns drop in the order the origin gives, and ticket, name and
    /// end stay at every width.
    #[test]
    fn the_columns_drop_by_priority_as_the_width_shrinks() {
        let rows = [row("NAR-9", "Poprawka raportów"), row("", "Druga zmiana")];
        let mut seen: Vec<(CostForm, bool, bool, bool)> = Vec::new();
        for width in (40..=240).rev() {
            let layout = layout(&rows, width);
            assert!(
                layout.ticket > 0 && layout.name > 0 && layout.end > 0,
                "{width}"
            );
            let state = (
                layout.form,
                layout.start > 0,
                layout.workflow > 0,
                layout.outcome > 0,
            );
            if seen.last() != Some(&state) {
                seen.push(state);
            }
        }
        assert_eq!(
            seen,
            [
                (CostForm::Full, true, true, true),
                (CostForm::Total, true, true, true),
                (CostForm::Money, true, true, true),
                (CostForm::Money, false, true, true),
                (CostForm::Money, false, false, true),
                (CostForm::Money, false, false, false),
            ]
        );
    }

    #[test]
    fn a_line_is_as_wide_as_its_layout_and_leaves_no_trailing_space() {
        let rows = [row("NAR-9", "Poprawka raportów"), row("", "Druga zmiana")];
        let styles = Styles::new(false);
        for width in (40..=240).rev() {
            let layout = layout(&rows, width);
            for row in &rows {
                let text: String = line(row, &layout, &styles, false)
                    .spans
                    .iter()
                    .map(|span| span.content.as_ref())
                    .collect();
                assert!(cells(&text) <= width, "{width}: {text:?}");
                assert_eq!(text, text.trim_end(), "{width}");
            }
        }
    }

    #[test]
    fn a_long_workflow_does_not_starve_the_name() {
        let mut long = row("NAR-9", "Poprawka raportów miesięcznych");
        long.workflow = "w".repeat(80);

        let layout = layout(&[long], 135);

        assert_eq!(layout.workflow, WORKFLOW_MAX);
        assert_eq!(layout.name, cells("Poprawka raportów miesięcznych"));
    }
}
