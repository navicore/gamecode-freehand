use crate::config::Pricing;
use crate::events::MeterSnapshot;
use crate::provider::Usage;
use crate::session::Meta;

/// Update token and cost counters on `meta` from one model response.
pub fn record_usage(meta: &mut Meta, usage: &Usage, pricing: Option<Pricing>) {
    let prompt = usage.prompt_tokens;
    let cached = usage.cached_tokens.min(prompt);
    let completion = usage.completion_tokens;

    meta.last_context_tokens = prompt;
    meta.input_tokens = meta.input_tokens.saturating_add(prompt);
    meta.cached_tokens = meta.cached_tokens.saturating_add(cached);
    meta.output_tokens = meta.output_tokens.saturating_add(completion);

    if let Some(cost) = usage.cost_usd {
        meta.cost_usd += cost;
    } else if let Some(p) = pricing {
        let uncached = prompt.saturating_sub(cached) as f64;
        let delta = (uncached * p.input_per_m
            + cached as f64 * p.cached_input_per_m
            + completion as f64 * p.output_per_m)
            / 1_000_000.0;
        meta.cost_usd += delta;
    } else {
        meta.cost_known = false;
    }
}

pub fn snapshot(meta: &Meta, context_window: Option<u64>, elapsed_s: f64) -> MeterSnapshot {
    let status_line = format_status_line(meta, context_window, elapsed_s);
    MeterSnapshot {
        turn: meta.turn,
        last_context_tokens: meta.last_context_tokens,
        context_window,
        input_tokens: meta.input_tokens,
        cached_tokens: meta.cached_tokens,
        output_tokens: meta.output_tokens,
        cost_usd: meta.cost_usd,
        cost_known: meta.cost_known,
        elapsed_s,
        status_line,
    }
}

pub fn format_status_line(meta: &Meta, context_window: Option<u64>, elapsed_s: f64) -> String {
    let window = context_window
        .map(|w| format!(" / {}", fmt_commas(w)))
        .unwrap_or_default();
    let cost = if meta.cost_known {
        format!(" | ${:.2}", meta.cost_usd)
    } else {
        String::new()
    };
    format!(
        "[harness] turn {} | context {}{} tokens | total in {} (cached {}) out {}{} | {:.1} min elapsed",
        meta.turn,
        fmt_commas(meta.last_context_tokens),
        window,
        fmt_commas(meta.input_tokens),
        fmt_commas(meta.cached_tokens),
        fmt_commas(meta.output_tokens),
        cost,
        elapsed_s / 60.0,
    )
}

pub fn fmt_commas(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (idx, ch) in s.chars().enumerate() {
        if idx > 0 && (s.len() - idx).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
