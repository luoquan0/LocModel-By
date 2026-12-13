use super::*;

// Deliberately separate from provider-reported usage. CJK costs more than Latin
// prose; reserve extra space for chat templates and image patch tokens.
pub(super) fn estimate(s: &str) -> usize {
    s.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c.is_ascii_whitespace() {
                1usize
            } else if c.is_ascii() {
                3
            } else {
                4
            }
        })
        .sum::<usize>()
        .div_ceil(3)
}
fn attachment_cost(a: &Attachment) -> usize {
    32 + estimate(&a.name)
        + if a.data_url.is_empty() {
            estimate(&a.text)
        } else {
            1024
        }
}
impl Studio {
    pub(super) fn context_window(&self) -> usize {
        if self.prefs.remote {
            self.prefs.remote_context as usize
        } else if self.engine.is_ready() {
            self.engine.config.ctx_size as usize
        } else {
            self.prefs.engine.ctx_size as usize
        }
    }
    pub(super) fn context_left(&self, index: usize, query: &str) -> usize {
        let c = &self.conversations[index];
        let history = c
            .messages
            .iter()
            .skip(c.summary_upto)
            .filter(|m| m.error.is_empty())
            .map(|m| {
                12 + estimate(&m.text) + m.attachments.iter().map(attachment_cost).sum::<usize>()
            })
            .sum::<usize>();
        let docs = if self.prefs.use_knowledge {
            estimate(&self.knowledge.context(query))
        } else {
            0
        };
        self.context_window().saturating_sub(
            history
                + docs
                + estimate(query)
                + estimate(&self.prefs.system_prompt)
                + estimate(&c.summary)
                + self.prefs.max_tokens as usize
                + 160,
        )
    }
}
pub(super) fn fit(files: &mut [Attachment], available: usize) -> Result<usize, String> {
    let fixed = files
        .iter()
        .map(|a| 32 + estimate(&a.name) + if a.data_url.is_empty() { 0 } else { 1024 })
        .sum::<usize>();
    let mut docs = files
        .iter()
        .enumerate()
        .filter(|(_, a)| !a.text.is_empty())
        .map(|(i, a)| (i, estimate(&a.text)))
        .collect::<Vec<_>>();
    docs.sort_by_key(|&(_, cost)| cost);
    if available == 0 || available < fixed + docs.iter().map(|(_, n)| (*n).min(48)).sum::<usize>() {
        return Err("剩余上下文不足，请压缩对话、减少附件或调小最大输出。".into());
    }
    let mut budget = available - fixed;
    let mut omitted = 0;
    let mut remaining = docs.len();
    for (i, cost) in docs {
        let share = budget / remaining;
        remaining -= 1;
        if cost <= share {
            budget -= cost;
            continue;
        }
        let text = &mut files[i].text;
        let mut units = share.saturating_sub(22) * 3;
        let end = text
            .char_indices()
            .find_map(|(index, c)| {
                let n = if c.is_ascii_alphanumeric() || c.is_ascii_whitespace() {
                    1
                } else if c.is_ascii() {
                    3
                } else {
                    4
                };
                if n > units {
                    Some(index)
                } else {
                    units -= n;
                    None
                }
            })
            .unwrap_or(text.len());
        let count = text[end..].chars().count();
        omitted += count;
        text.truncate(end);
        text.push_str(&format!("\n[省略 {count} 字符]"));
        budget = budget.saturating_sub(share);
    }
    Ok(omitted)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shares_remaining_space_and_preserves_unicode() {
        let mut files = vec![
            Attachment {
                text: "长文🌲".repeat(80000),
                ..Default::default()
            },
            Attachment {
                text: "short text".into(),
                ..Default::default()
            },
        ];
        assert!(fit(&mut files, 900).unwrap() > 100000);
        assert_eq!(files[1].text, "short text");
        assert!(files.iter().map(attachment_cost).sum::<usize>() <= 900);
        assert!(fit(&mut files, 10).is_err());
    }
    #[test]
    fn large_windows_keep_large_attachments() {
        let mut files = vec![Attachment {
            text: "文".repeat(120000),
            ..Default::default()
        }];
        assert_eq!(fit(&mut files, 240000).unwrap(), 0);
    }
}
