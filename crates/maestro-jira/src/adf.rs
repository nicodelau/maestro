use serde_json::Value;

const MAX_ADF_DEPTH: usize = 64;

/// Converts an Atlassian Document Format (ADF) JSON value into Markdown.
///
/// Supports `paragraph`, `heading`, `bulletList`, `orderedList`, `codeBlock`,
/// inline `code`, `link`, and `hardBreak`; unknown nodes degrade to plain text.
pub fn adf_to_markdown(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        Value::Object(_) => render_block_node(value, 0, 0).trim().to_string(),
        Value::Array(items) => {
            let mut blocks = Vec::new();
            for item in items {
                let rendered = render_block_node(item, 0, 0);
                if !rendered.trim().is_empty() {
                    blocks.push(rendered);
                }
            }
            blocks.join("\n\n")
        }
        other => other.to_string(),
    }
}

fn render_block_node(node: &Value, list_indent: usize, depth: usize) -> String {
    if depth >= MAX_ADF_DEPTH {
        return String::new();
    }

    let Some(obj) = node.as_object() else {
        return match node {
            Value::String(s) => s.clone(),
            _ => String::new(),
        };
    };

    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    let children = obj
        .get("content")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    match node_type {
        "doc" => render_block_children(children, list_indent, depth + 1),
        "paragraph" => render_inline_children(children, depth + 1),
        "heading" => {
            let level = obj
                .get("attrs")
                .and_then(|a| a.get("level"))
                .and_then(Value::as_u64)
                .map_or(1usize, |n| (n as usize).clamp(1, 6));
            let text = render_inline_children(children, depth + 1);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                String::new()
            } else {
                format!("{} {trimmed}", "#".repeat(level))
            }
        }
        "bulletList" => render_list(children, None, list_indent, depth + 1),
        "orderedList" => {
            let start = obj
                .get("attrs")
                .and_then(|a| a.get("order"))
                .and_then(Value::as_u64)
                .unwrap_or(1);
            render_list(children, Some(start), list_indent, depth + 1)
        }
        "codeBlock" => render_code_block(obj, children, depth + 1),
        "hardBreak" => "\n".to_string(),
        "text" => render_text_node(obj),
        _ => {
            if !children.is_empty() {
                render_block_children(children, list_indent, depth + 1)
            } else {
                extract_leaf_fallback(obj)
            }
        }
    }
}

fn render_block_children(children: &[Value], list_indent: usize, depth: usize) -> String {
    let mut parts = Vec::new();
    for child in children {
        let rendered = render_block_node(child, list_indent, depth);
        if !rendered.trim().is_empty() {
            parts.push(rendered);
        }
    }
    parts.join("\n\n")
}

fn render_list(items: &[Value], start: Option<u64>, indent: usize, depth: usize) -> String {
    if depth >= MAX_ADF_DEPTH {
        return String::new();
    }
    let mut lines = Vec::new();
    let pad = " ".repeat(indent);

    for (idx, item) in items.iter().enumerate() {
        let marker = match start {
            Some(base) => format!("{}. ", base.saturating_add(idx as u64)),
            None => "- ".to_string(),
        };
        let child_indent = indent + 2;

        let item_children = item
            .get("content")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]);

        if item_children.is_empty() {
            let text = render_inline_node(item, depth + 1);
            if !text.trim().is_empty() {
                lines.push(format!("{pad}{marker}{}", text.trim()));
            }
            continue;
        }

        let mut first_written = false;
        for child in item_children {
            let child_type = child.get("type").and_then(Value::as_str).unwrap_or("");
            if matches!(child_type, "bulletList" | "orderedList") {
                let nested = render_block_node(child, child_indent, depth + 1);
                if !nested.trim().is_empty() {
                    lines.push(nested);
                }
                continue;
            }

            let rendered = render_block_node(child, child_indent, depth + 1);
            if rendered.trim().is_empty() {
                continue;
            }

            let mut rendered_lines = rendered.lines();
            if !first_written {
                if let Some(first_line) = rendered_lines.next() {
                    lines.push(format!("{pad}{marker}{first_line}"));
                }
                first_written = true;
            } else if let Some(first_line) = rendered_lines.next() {
                lines.push(format!("{}{first_line}", " ".repeat(child_indent)));
            }
            for cont in rendered_lines {
                lines.push(format!("{}{cont}", " ".repeat(child_indent)));
            }
        }
    }

    lines.join("\n")
}

fn render_code_block(
    obj: &serde_json::Map<String, Value>,
    children: &[Value],
    depth: usize,
) -> String {
    let lang = obj
        .get("attrs")
        .and_then(|a| a.get("language"))
        .and_then(Value::as_str)
        .map(sanitize_code_lang)
        .unwrap_or_default();

    let mut code = String::new();
    for child in children {
        collect_plain_text(child, &mut code, depth);
    }

    let fence_len = max_backtick_run(&code).max(2) + 1;
    let fence = "`".repeat(fence_len);
    let trimmed = code.trim_end_matches('\n');
    if lang.is_empty() {
        format!("{fence}\n{trimmed}\n{fence}")
    } else {
        format!("{fence}{lang}\n{trimmed}\n{fence}")
    }
}

fn sanitize_code_lang(lang: &str) -> String {
    lang.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+' | '#' | '.'))
        .collect()
}

fn max_backtick_run(s: &str) -> usize {
    let mut best = 0usize;
    let mut current = 0usize;
    for byte in s.bytes() {
        if byte == b'`' {
            current += 1;
            best = best.max(current);
        } else {
            current = 0;
        }
    }
    best
}

fn collect_plain_text(node: &Value, out: &mut String, depth: usize) {
    if depth >= MAX_ADF_DEPTH {
        return;
    }
    let Some(obj) = node.as_object() else {
        if let Some(s) = node.as_str() {
            out.push_str(s);
        }
        return;
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    if node_type == "hardBreak" {
        out.push('\n');
        return;
    }
    if let Some(text) = obj.get("text").and_then(Value::as_str) {
        out.push_str(text);
    }
    if let Some(children) = obj.get("content").and_then(Value::as_array) {
        for child in children {
            collect_plain_text(child, out, depth + 1);
        }
    }
}

fn render_inline_children(children: &[Value], depth: usize) -> String {
    if depth >= MAX_ADF_DEPTH {
        return String::new();
    }
    let mut out = String::new();
    for child in children {
        out.push_str(&render_inline_node(child, depth + 1));
    }
    out
}

fn render_inline_node(node: &Value, depth: usize) -> String {
    if depth >= MAX_ADF_DEPTH {
        return String::new();
    }
    let Some(obj) = node.as_object() else {
        return node.as_str().unwrap_or("").to_string();
    };
    let node_type = obj.get("type").and_then(Value::as_str).unwrap_or("");
    match node_type {
        "text" => render_text_node(obj),
        "hardBreak" => "\n".to_string(),
        _ => {
            if let Some(children) = obj.get("content").and_then(Value::as_array) {
                render_inline_children(children, depth + 1)
            } else {
                extract_leaf_fallback(obj)
            }
        }
    }
}

fn render_text_node(obj: &serde_json::Map<String, Value>) -> String {
    let raw = obj.get("text").and_then(Value::as_str).unwrap_or("");
    let marks = obj
        .get("marks")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);

    let mut is_code = false;
    let mut link_href: Option<&str> = None;

    for mark in marks {
        let Some(mark_type) = mark.get("type").and_then(Value::as_str) else {
            continue;
        };
        match mark_type {
            "code" => is_code = true,
            "link" => {
                if let Some(href) = mark
                    .get("attrs")
                    .and_then(|a| a.get("href"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    link_href = Some(href);
                }
            }
            _ => {}
        }
    }

    let formatted = if is_code {
        format_inline_code(raw)
    } else {
        raw.to_string()
    };

    match link_href {
        Some(href) => format!("[{formatted}]({href})"),
        None => formatted,
    }
}

fn format_inline_code(text: &str) -> String {
    let tick_len = max_backtick_run(text) + 1;
    let ticks = "`".repeat(tick_len);
    if text.starts_with('`') || text.ends_with('`') {
        format!("{ticks} {text} {ticks}")
    } else {
        format!("{ticks}{text}{ticks}")
    }
}

fn extract_leaf_fallback(obj: &serde_json::Map<String, Value>) -> String {
    if let Some(text) = obj.get("text").and_then(Value::as_str) {
        return text.to_string();
    }
    if let Some(attrs) = obj.get("attrs").and_then(Value::as_object) {
        if let Some(text) = attrs.get("text").and_then(Value::as_str) {
            return text.to_string();
        }
        if let Some(url) = attrs.get("url").and_then(Value::as_str) {
            return url.to_string();
        }
    }
    String::new()
}

/// Extracts an acceptance-criteria section from Markdown under a heading matching
/// `Criterios de aceptación` (with or without accent) or `Acceptance criteria` (spec 0004 D19).
pub fn extract_acceptance_section(markdown: &str) -> Option<String> {
    let mut in_fence = false;
    let mut fence_marker: Option<(char, usize)> = None;
    let mut capture_level: Option<usize> = None;
    let mut captured: Vec<&str> = Vec::new();

    for line in markdown.lines() {
        let trimmed = line.trim_start();
        if let Some((ch, len)) = parse_fence_line(trimmed) {
            if in_fence {
                if fence_marker.is_some_and(|(open_ch, open_len)| {
                    open_ch == ch && len >= open_len && trimmed.trim_end().chars().all(|c| c == ch)
                }) {
                    in_fence = false;
                    fence_marker = None;
                }
            } else {
                in_fence = true;
                fence_marker = Some((ch, len));
            }
            if capture_level.is_some() {
                captured.push(line);
            }
            continue;
        }

        let heading = (!in_fence).then(|| parse_atx_heading(trimmed)).flatten();
        if let Some((level, title)) = heading {
            if let Some(active_level) = capture_level {
                if level <= active_level {
                    break;
                }
                captured.push(line);
                continue;
            }
            if is_acceptance_heading(title) {
                capture_level = Some(level);
                continue;
            }
        }

        if capture_level.is_some() {
            captured.push(line);
        }
    }

    let body = captured.join("\n").trim().to_string();
    (!body.is_empty()).then_some(body)
}

fn parse_fence_line(trimmed: &str) -> Option<(char, usize)> {
    let first = trimmed.chars().next()?;
    if first != '`' && first != '~' {
        return None;
    }
    let count = trimmed.chars().take_while(|&c| c == first).count();
    (count >= 3).then_some((first, count))
}

fn parse_atx_heading(trimmed: &str) -> Option<(usize, &str)> {
    let hashes = trimmed.bytes().take_while(|&b| b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    let rest = &trimmed[hashes..];
    if !rest.starts_with(' ') && !rest.starts_with('\t') {
        return None;
    }
    let title = rest.trim().trim_end_matches('#').trim();
    Some((hashes, title))
}

fn is_acceptance_heading(title: &str) -> bool {
    let normalized = title
        .trim()
        .trim_end_matches(':')
        .trim()
        .to_lowercase()
        .replace('ó', "o");
    normalized == "criterios de aceptacion" || normalized == "acceptance criteria"
}
