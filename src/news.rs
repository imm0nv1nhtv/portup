//! Gentoo news: list the recent items, mark the unread ones, and read the
//! ones the user picks by number.
//!
//! `eselect news read <n>` marks item n as read, so nothing is read unless
//! the user asked for it.

use crate::error::Result;
use crate::runner::Cmd;
use crate::ui;
use crate::update::Ctx;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    /// The number `eselect news read` takes.
    pub index: u32,
    pub unread: bool,
    pub date: String,
    pub title: String,
}

/// Parse `eselect news list`: `  [30]  N  2026-11-20  Title` (the `N` marks
/// an unread item).
pub fn parse_list(text: &str) -> Vec<Item> {
    text.lines()
        .filter_map(|l| {
            let rest = l.trim_start().strip_prefix('[')?;
            let (index, rest) = rest.split_once(']')?;
            let index: u32 = index.trim().parse().ok()?;
            let mut rest = rest.trim_start();
            let unread = match rest.strip_prefix("N ") {
                Some(r) => {
                    rest = r.trim_start();
                    true
                }
                None => false,
            };
            let (date, title) = rest.split_once(char::is_whitespace)?;
            Some(Item {
                index,
                unread,
                date: date.to_string(),
                title: title.trim().to_string(),
            })
        })
        .collect()
}

/// The items to show: the latest `count`, plus any older unread one.
pub fn recent(items: &[Item], count: usize) -> Vec<Item> {
    let start = items.len().saturating_sub(count);
    items
        .iter()
        .enumerate()
        .filter(|(i, it)| *i >= start || it.unread)
        .map(|(_, it)| it.clone())
        .collect()
}

pub fn list(ctx: &Ctx) -> Result<Vec<Item>> {
    // `eselect news list` exits non-zero on some versions even when it
    // lists the items, so its exit code is ignored.
    let cmd = Cmd::new("eselect").args(["news", "list"]);
    Ok(parse_list(&ctx.probe(&cmd)?.stdout))
}

/// When the list is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Before an update: only when there is unread news.
    BeforeUpdate,
    /// `portup news`: always.
    Browse,
}

/// List recent news and read the items the user picks. Returns how many
/// items were read.
pub fn step(ctx: &Ctx, mode: Mode, count: usize) -> Result<usize> {
    let items = list(ctx)?;
    let unread = items.iter().filter(|i| i.unread).count();
    if mode == Mode::BeforeUpdate && unread == 0 {
        ui::done("No unread news.");
        return Ok(0);
    }
    let shown = recent(&items, count.max(1));
    if shown.is_empty() {
        ui::done("No news items.");
        return Ok(0);
    }
    ui::heading("Gentoo news");
    for (n, it) in shown.iter().enumerate() {
        let tag = if it.unread {
            format!(" {}", ui::paint("1;32", "[NEW]"))
        } else {
            String::new()
        };
        println!("    {} - {}  {}{tag}", n + 1, it.date, it.title);
    }
    println!();
    let question = match mode {
        Mode::BeforeUpdate => {
            "Select the news to read (e.g. 1 3 5), 0 to read them all, or press Enter to go on with the update:"
        }
        Mode::Browse => {
            "Select the news to read (e.g. 1 3 5), 0 to read them all, or press Enter to quit:"
        }
    };
    let picked = loop {
        let answer = ctx.line(question);
        match ui::parse_selection(&answer, shown.len()) {
            Some(p) => break p,
            None => ui::warn("Invalid input"),
        }
    };
    if picked.is_empty() {
        return Ok(0);
    }
    let mut text = String::new();
    for n in &picked {
        let it = &shown[n - 1];
        let read = Cmd::new("eselect").args(["news", "read", &it.index.to_string()]);
        if ctx.dry_run {
            println!("    [dry-run] would run: {}", read.display());
            continue;
        }
        let out = ctx.r.output(&read)?.check(&read)?;
        text.push_str(&out.stdout);
        text.push('\n');
    }
    if !text.is_empty() {
        ui::page(ctx.r, &text)?;
    }
    Ok(picked.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runner::fake::fixture;

    #[test]
    fn parses_real_and_unread_lists() {
        let all = parse_list(&fixture("real-eselect-news-list-all-read.txt"));
        assert!(all.len() >= 19);
        assert_eq!(all[0].index, 1);
        assert_eq!(all[0].date, "2018-08-07");
        assert_eq!(all[0].title, "Migration required for OpenSSH with LDAP");
        assert!(all.iter().all(|i| !i.unread));
        let unread = parse_list(&fixture("synthetic-eselect-news-list-unread.txt"));
        assert!(unread.iter().any(|i| i.unread));
    }

    #[test]
    fn recent_keeps_old_unread() {
        let item = |index, unread| Item {
            index,
            unread,
            date: "2026-01-01".into(),
            title: format!("t{index}"),
        };
        let items = vec![
            item(1, true),
            item(2, false),
            item(3, false),
            item(4, false),
        ];
        let r: Vec<u32> = recent(&items, 2).iter().map(|i| i.index).collect();
        assert_eq!(r, vec![1, 3, 4]);
    }
}
