//! What a whole task used, added up from the positions of its timeline.
//!
//! The server adds it up for the task list and the clients for the task
//! header, with this one function, so the two cannot differ.

use serde::{Deserialize, Serialize};

use super::{PositionUsage, SubagentStats, Timeline, TokenCounts};

/// The usage of all positions of a task, a part no position reported being
/// `None`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct TaskUsage {
    #[serde(default)]
    pub total: Option<TokenCounts>,
    #[serde(default)]
    pub subagents: Option<TokenCounts>,
    #[serde(default)]
    pub subagent_count: Option<u32>,
    /// The tokens of the subagents together, without a split in and out.
    #[serde(default)]
    pub subagent_tokens: Option<u64>,
    #[serde(default)]
    pub cost_usd: Option<f64>,
    /// What the subagents cost, when the harness says. It never does today,
    /// so it stays `None` and the line shows no cost for them.
    #[serde(default)]
    pub subagent_cost_usd: Option<f64>,
    /// What the conductor used, on the positions and in its runs without a
    /// position, apart from the above.
    #[serde(default)]
    pub conductor_total: Option<TokenCounts>,
    #[serde(default)]
    pub conductor_cost_usd: Option<f64>,
    /// How many subagents the conductor started; their cost is in
    /// `conductor_cost_usd`.
    #[serde(default)]
    pub conductor_subagent_count: Option<u32>,
    /// The tokens of the conductor's subagents together.
    #[serde(default)]
    pub conductor_subagent_tokens: Option<u64>,
}

impl TaskUsage {
    /// Whether the conductor reported anything.
    pub fn has_conductor(&self) -> bool {
        self.conductor_total.is_some()
            || self.conductor_cost_usd.is_some()
            || self.conductor_subagent_count.is_some()
            || self.conductor_subagent_tokens.is_some()
    }

    /// The cost of the agents and the conductor together; `None` when
    /// neither reported one.
    pub fn combined_cost_usd(&self) -> Option<f64> {
        add(self.cost_usd, self.conductor_cost_usd, |a, b| a + b)
    }
}

/// How many subagents one step started: the count the harness gave, else
/// the number of subagents in its stats; `None` when neither is above zero.
/// The task header and the step rows both read the count here.
pub fn subagent_count_of(usage: &PositionUsage) -> Option<u32> {
    usage.subagent_count.filter(|count| *count > 0).or_else(|| {
        usage
            .subagent_stats
            .map(|stats| stats.spawned)
            .filter(|spawned| *spawned > 0)
    })
}

/// The tokens of subagents that ran, when the harness gave them.
fn spawned_tokens(stats: Option<SubagentStats>) -> Option<u64> {
    stats
        .filter(|stats| stats.spawned > 0 && stats.tokens > 0)
        .map(|stats| stats.tokens)
}

/// How many subagents ran, when above zero.
fn spawned_count(stats: Option<SubagentStats>) -> Option<u32> {
    stats
        .map(|stats| stats.spawned)
        .filter(|spawned| *spawned > 0)
}

/// The sum of the usage of the positions of `timeline` and of what its
/// conductor used in runs without a position; `None` when nothing reported
/// any.
pub fn sum(timeline: &Timeline) -> Option<TaskUsage> {
    let mut sum: Option<TaskUsage> = None;
    for usage in timeline
        .positions
        .iter()
        .filter_map(|position| position.usage)
    {
        let so_far = sum.unwrap_or_default();
        sum = Some(TaskUsage {
            total: add(so_far.total, usage.total, TokenCounts::plus),
            subagents: add(so_far.subagents, usage.subagents, TokenCounts::plus),
            subagent_count: add(
                so_far.subagent_count,
                subagent_count_of(&usage),
                u32::saturating_add,
            ),
            subagent_tokens: add(
                so_far.subagent_tokens,
                spawned_tokens(usage.subagent_stats),
                u64::saturating_add,
            ),
            cost_usd: add(so_far.cost_usd, usage.cost_usd, |a, b| a + b),
            subagent_cost_usd: None,
            ..with_conductor(
                so_far,
                usage.conductor_total,
                usage.conductor_cost_usd,
                usage.conductor_subagent_stats,
            )
        });
    }
    if let Some(bucket) = timeline.conductor_usage {
        sum = Some(with_conductor(
            sum.unwrap_or_default(),
            bucket.total,
            bucket.cost_usd,
            bucket.subagent_stats,
        ));
    }
    sum.filter(|usage| {
        usage.total.is_some()
            || usage.subagents.is_some()
            || usage.subagent_count.is_some()
            || usage.subagent_tokens.is_some()
            || usage.cost_usd.is_some()
            || usage.has_conductor()
    })
}

/// `so_far` with one more reading of the conductor's use added.
fn with_conductor(
    so_far: TaskUsage,
    total: Option<TokenCounts>,
    cost_usd: Option<f64>,
    stats: Option<SubagentStats>,
) -> TaskUsage {
    TaskUsage {
        conductor_total: add(so_far.conductor_total, total, TokenCounts::plus),
        conductor_cost_usd: add(so_far.conductor_cost_usd, cost_usd, |a, b| a + b),
        conductor_subagent_count: add(
            so_far.conductor_subagent_count,
            spawned_count(stats),
            u32::saturating_add,
        ),
        conductor_subagent_tokens: add(
            so_far.conductor_subagent_tokens,
            spawned_tokens(stats),
            u64::saturating_add,
        ),
        ..so_far
    }
}

fn add<T: Copy>(a: Option<T>, b: Option<T>, plus: impl Fn(T, T) -> T) -> Option<T> {
    match (a, b) {
        (Some(a), Some(b)) => Some(plus(a, b)),
        (a, b) => a.or(b),
    }
}
