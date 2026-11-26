use maestro_core::ProjectId;

use crate::projection::TabBadge;

/// Entry shown in the fuzzy project picker (`Ctrl-a w`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    pub id: ProjectId,
    pub name: String,
    pub repo: String,
    pub badge: TabBadge,
    pub tokens: u64,
}

/// Interactive state for the project picker modal.
#[derive(Debug, Clone, Default)]
pub struct ProjectPicker {
    pub query: String,
    pub selected: usize,
    pub items: Vec<PickerItem>,
}

impl ProjectPicker {
    pub fn new(items: Vec<PickerItem>) -> Self {
        Self {
            query: String::new(),
            selected: 0,
            items,
        }
    }

    pub fn push_char(&mut self, c: char) {
        self.query.push(c);
        self.selected = 0;
    }

    pub fn pop_char(&mut self) {
        self.query.pop();
        self.selected = 0;
    }

    pub fn filtered(&self) -> Vec<(usize, &PickerItem)> {
        let mut scored: Vec<(i64, usize, &PickerItem)> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(idx, item)| {
                let name_score = fuzzy_match(&self.query, &item.name);
                let repo_score = fuzzy_match(&self.query, repo_basename(&item.repo));
                let best = match (name_score, repo_score) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }?;
                Some((best, idx, item))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored
            .into_iter()
            .map(|(_, idx, item)| (idx, item))
            .collect()
    }

    pub fn move_up(&mut self) {
        let count = self.filtered().len();
        if count > 0 {
            self.selected = if self.selected == 0 {
                count - 1
            } else {
                self.selected - 1
            };
        }
    }

    pub fn move_down(&mut self) {
        let count = self.filtered().len();
        if count > 0 {
            self.selected = (self.selected + 1) % count;
        }
    }

    pub fn selected_item(&self) -> Option<&PickerItem> {
        let filtered = self.filtered();
        filtered.get(self.selected).map(|(_, item)| *item)
    }
}

fn repo_basename(repo: &str) -> &str {
    let trimmed = repo.trim_end_matches(['/', '\\']);
    trimmed
        .rsplit(['/', '\\'])
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or(repo)
}

/// Case-insensitive subsequence fuzzy matcher returning a relevance score.
pub fn fuzzy_match(query: &str, candidate: &str) -> Option<i64> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return Some(0);
    }

    let c_lower: Vec<char> = candidate.to_ascii_lowercase().chars().collect();
    let mut score: i64 = 0;
    let mut c_idx = 0usize;
    let mut prev_matched = false;

    for q_ch in q.chars() {
        let mut found = None;
        while c_idx < c_lower.len() {
            if c_lower[c_idx] == q_ch {
                found = Some(c_idx);
                c_idx += 1;
                break;
            }
            c_idx += 1;
        }
        let pos = found?;
        score += 1;
        if prev_matched {
            score += 4;
        }
        if pos == 0
            || matches!(
                c_lower.get(pos.saturating_sub(1)),
                Some('/' | '-' | '_' | ' ')
            )
        {
            score += 3;
        }
        prev_matched = true;
    }

    Some(score)
}
