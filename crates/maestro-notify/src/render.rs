use maestro_core::{validate_ticket_key, NotifyEvent, NotifyKind};

use crate::config::Detail;

pub const MAX_BODY_CHARS: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub title: String,
    pub body: String,
    pub priority: &'static str,
    pub tags: &'static str,
}

impl Rendered {
    /// Returns the HTTP headers produced for ntfy delivery.
    /// Every header name and value must remain printable ASCII.
    pub fn headers(&self) -> [(&'static str, &str); 3] {
        [
            ("Title", self.title.as_str()),
            ("Priority", self.priority),
            ("Tags", self.tags),
        ]
    }
}

/// Renders a typed `NotifyEvent` into a bounded ntfy payload.
/// Never includes prompts, responses, stderr, paths, inputs, or the topic.
pub fn render(ev: &NotifyEvent, detail: Detail) -> Rendered {
    let title = format!("maestro - {}", ev.profile);
    let priority = ev.kind.priority();
    let tags = tags_for(ev.kind);

    let base = match ev.kind {
        NotifyKind::Fallback => {
            let step = ev.step.as_ref().map(|s| s.as_str()).unwrap_or("-");
            let code = ev.code.map(|c| c.as_str()).unwrap_or("QUOTA_EXHAUSTED");
            format!("fallback claude→agy en {step} ({code}) · job {}", ev.job)
        }
        NotifyKind::WaitingApproval => {
            let approval_id = ev.approval_id.as_deref().unwrap_or("-");
            format!("aprobación pendiente {approval_id}")
        }
        NotifyKind::JobBlocked => {
            let step = ev.step.as_ref().map(|s| s.as_str()).unwrap_or("-");
            let code = ev.code.map(|c| c.as_str()).unwrap_or("UNKNOWN");
            format!("job {} bloqueado en {step}: {code}", ev.job)
        }
        NotifyKind::JobDone => {
            let tokens = ev.tokens_total.unwrap_or(0);
            format!("job {} terminado · {tokens} tokens", ev.job)
        }
        NotifyKind::Test => format!("maestro {}: prueba ok", ev.profile),
    };

    let ticket_key = if ev.kind == NotifyKind::Test {
        None
    } else {
        ev.ticket
            .as_deref()
            .map(str::trim)
            .filter(|tk| validate_ticket_key(tk).is_ok())
    };

    let with_ticket = match ticket_key {
        Some(tk) => format!("[{tk}] {base}"),
        None => base,
    };

    let full = match (ev.kind, detail) {
        (NotifyKind::Test, _) | (_, Detail::Minimal) => with_ticket,
        (_, Detail::Names) => format!("{with_ticket} · {} · {}", ev.project, ev.workflow),
    };

    Rendered {
        title,
        body: truncate_chars(full, MAX_BODY_CHARS),
        priority,
        tags,
    }
}

fn tags_for(kind: NotifyKind) -> &'static str {
    match kind {
        NotifyKind::Fallback => "warning,arrows_counterclockwise",
        NotifyKind::WaitingApproval => "bell,hourglass",
        NotifyKind::JobBlocked => "rotating_light,x",
        NotifyKind::JobDone => "white_check_mark",
        NotifyKind::Test => "test_tube",
    }
}

fn truncate_chars(s: String, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s;
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    out.push('…');
    out
}
