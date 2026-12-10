//! Finder's groups: a folder's entries under headings by name, date, size or
//! kind. A heading sits between rows of the list and the grid, so the
//! selection and the keys still step over entries alone.

use crate::preferences::GroupBy;
use chrono::{DateTime, Datelike, Local, NaiveDate};
use gpui::SharedString;
use monodrive_core::entries::{Entry, Kind};
use std::borrow::Cow;
use std::ops::Range;
use std::path::Path;

/// A heading's height in the grid: the list's band and the room above it.
pub(in crate::browser) const GRID_HEAD: f32 = 36.;

/// A listing's order under its headings.
pub(in crate::browser) struct Grouped {
    /// The listing's entries, by their index in it, in the order they show.
    pub(in crate::browser) order: Vec<usize>,
    /// Each heading, after how many entries of `order` it comes.
    pub(in crate::browser) heads: Vec<(usize, SharedString)>,
}

/// Puts `entries`, already sorted, under `by`'s headings in Finder's order:
/// newest, largest and A first, folders before files. Each group keeps the
/// sort it came in.
pub(in crate::browser) fn group(entries: &[Entry], by: GroupBy, today: NaiveDate) -> Grouped {
    let keys: Vec<(u32, Cow<'static, str>)> =
        entries.iter().map(|entry| key(entry, by, today)).collect();
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|&a, &b| keys[a].cmp(&keys[b]));
    let heads = order
        .iter()
        .enumerate()
        .filter(|&(at, &ix)| at == 0 || keys[order[at - 1]] != keys[ix])
        .map(|(at, &ix)| (at, SharedString::from(keys[ix].1.to_string())))
        .collect();
    Grouped { order, heads }
}

/// Where `entry` goes: its group's place among the others, and its heading.
fn key(entry: &Entry, by: GroupBy, today: NaiveDate) -> (u32, Cow<'static, str>) {
    const KB: u64 = 1_000;
    const MB: u64 = 1_000 * KB;
    const GB: u64 = 1_000 * MB;
    match (by, entry.kind) {
        (GroupBy::Name, _) => match entry.name.chars().next().filter(|c| c.is_alphabetic()) {
            Some(first) => (1, first.to_uppercase().collect::<String>().into()),
            None => (0, "#".into()),
        },
        (GroupBy::Modified, _) => modified(entry.modified, today),
        (GroupBy::Size | GroupBy::Kind, Kind::Dir) => (0, "Folders".into()),
        (GroupBy::Size, Kind::File) => match entry.size {
            size if size >= GB => (1, "Over 1 GB".into()),
            size if size >= 100 * MB => (2, "100 MB to 1 GB".into()),
            size if size >= MB => (3, "1 MB to 100 MB".into()),
            size if size >= 100 * KB => (4, "100 KB to 1 MB".into()),
            _ => (5, "Under 100 KB".into()),
        },
        (GroupBy::Size, _) => (6, "Other".into()),
        (GroupBy::Kind, Kind::Link) => (1, "Aliases".into()),
        (GroupBy::Kind, Kind::File) => match Path::new(&entry.name).extension() {
            Some(extension) => (
                1,
                format!("{} Files", extension.to_string_lossy().to_uppercase()).into(),
            ),
            None => (1, "Documents".into()),
        },
        (GroupBy::Kind, Kind::Other) => (2, "Other".into()),
    }
}

/// Finder's dates: the last days by name, then this year's months, then years.
fn modified(secs: u64, today: NaiveDate) -> (u32, Cow<'static, str>) {
    let date = i64::try_from(secs)
        .ok()
        .and_then(|secs| DateTime::from_timestamp(secs, 0))
        .map_or(today, |time| time.with_timezone(&Local).date_naive());
    match (today - date).num_days() {
        ..=0 => (0, "Today".into()),
        1 => (1, "Yesterday".into()),
        2..=7 => (2, "Previous 7 Days".into()),
        8..=30 => (3, "Previous 30 Days".into()),
        _ if date.year() == today.year() => {
            (16 - date.month(), date.format("%B").to_string().into())
        }
        _ => (
            16 + today.year().abs_diff(date.year()),
            date.year().to_string().into(),
        ),
    }
}

/// The headings among a list's or grid's rows.
#[derive(Default)]
pub(in crate::browser) struct Groups {
    heads: Vec<Head>,
}

struct Head {
    /// The first row under it, counted without headings.
    at: usize,
    /// Its own row, counted with them.
    row: usize,
    heading: Heading,
}

/// What a heading says: its group's title, how many it holds, and whether
/// it shows them or is collapsed.
#[derive(Clone, Debug, PartialEq)]
pub(in crate::browser) struct Heading {
    pub(in crate::browser) label: SharedString,
    pub(in crate::browser) count: usize,
    pub(in crate::browser) open: bool,
}

/// A row of the list, counted with its headings.
#[derive(Debug, PartialEq)]
pub(in crate::browser) enum ListRow {
    Head(Heading),
    /// The row this is when headings aren't counted.
    Row(usize),
}

/// A line of a grouped grid.
#[derive(Debug, PartialEq)]
pub(in crate::browser) enum GridLine {
    Head(Heading),
    Cells(Range<usize>),
}

/// How a grouped grid lays out: cells across, a row of cells' height and a
/// heading's.
#[derive(Clone, Copy)]
pub(in crate::browser) struct GridShape {
    pub(in crate::browser) across: usize,
    pub(in crate::browser) cell: f32,
    pub(in crate::browser) head: f32,
}

impl Groups {
    /// Each heading with the row, uncounted, that it comes before.
    pub(in crate::browser) fn new(heads: impl IntoIterator<Item = (usize, Heading)>) -> Self {
        let heads = heads
            .into_iter()
            .enumerate()
            .map(|(before, (at, heading))| Head {
                at,
                row: at + before,
                heading,
            })
            .collect();
        Self { heads }
    }

    pub(in crate::browser) fn is_empty(&self) -> bool {
        self.heads.is_empty()
    }

    /// How many rows `rows` are with their headings.
    pub(in crate::browser) fn row_count(&self, rows: usize) -> usize {
        rows + self.heads.len()
    }

    pub(in crate::browser) fn at(&self, row: usize) -> ListRow {
        let before = self.heads.partition_point(|head| head.row <= row);
        match before.checked_sub(1).map(|ix| &self.heads[ix]) {
            Some(head) if head.row == row => ListRow::Head(head.heading.clone()),
            _ => ListRow::Row(row - before),
        }
    }

    /// Row `row`, counted with the headings.
    pub(in crate::browser) fn row_of(&self, row: usize) -> usize {
        row + self.heads.partition_point(|head| head.at <= row)
    }

    /// The rows, uncounted, that `rows` counted with the headings cover.
    pub(in crate::browser) fn rows_in(&self, rows: Range<usize>) -> Range<usize> {
        let uncounted = |row: usize| row - self.heads.partition_point(|head| head.row < row);
        uncounted(rows.start)..uncounted(rows.end).max(uncounted(rows.start))
    }

    /// Whether a heading sits between row `ix` and the one `step` from it.
    pub(in crate::browser) fn splits(&self, ix: usize, step: isize) -> bool {
        let next = ix.saturating_add_signed(step);
        let between = ix.min(next) + 1..=ix.max(next);
        self.heads.iter().any(|head| between.contains(&head.at))
    }

    /// The group holding entry `ix`.
    fn of(&self, ix: usize) -> usize {
        self.heads
            .partition_point(|head| head.at <= ix)
            .saturating_sub(1)
    }

    /// The entries of group `group`, in a listing of `len`.
    fn entries(&self, group: usize, len: usize) -> Range<usize> {
        let end = self.heads.get(group + 1).map_or(len, |head| head.at);
        self.heads[group].at..end
    }

    /// Each group's top in the grid, and then the grid's height.
    fn tops(&self, len: usize, shape: GridShape) -> Vec<f32> {
        let mut top = 0.;
        let mut tops = Vec::with_capacity(self.heads.len() + 1);
        for group in 0..self.heads.len() {
            tops.push(top);
            let rows = self.entries(group, len).len().div_ceil(shape.across);
            top += shape.head + rows as f32 * shape.cell;
        }
        tops.push(top);
        tops
    }

    pub(in crate::browser) fn grid_height(&self, len: usize, shape: GridShape) -> f32 {
        self.tops(len, shape).last().copied().unwrap_or(0.)
    }

    /// The grid's lines that `from..to` overlaps, each with its top.
    pub(in crate::browser) fn grid_lines(
        &self,
        len: usize,
        shape: GridShape,
        from: f32,
        to: f32,
    ) -> Vec<(f32, GridLine)> {
        let tops = self.tops(len, shape);
        let mut lines = Vec::new();
        for (group, head) in self.heads.iter().enumerate() {
            let (top, bottom) = (tops[group], tops[group + 1]);
            if bottom <= from || top >= to {
                continue;
            }
            if top + shape.head > from {
                lines.push((top, GridLine::Head(head.heading.clone())));
            }
            let entries = self.entries(group, len);
            let cells = top + shape.head;
            let rows = entries.len().div_ceil(shape.across);
            for row in span(from - cells, to - cells, shape.cell, rows) {
                let start = entries.start + row * shape.across;
                let end = (start + shape.across).min(entries.end);
                lines.push((cells + row as f32 * shape.cell, GridLine::Cells(start..end)));
            }
        }
        lines
    }

    /// The top of the grid's row of cells that holds entry `ix`, its column
    /// there, and the top of what shows it: its group's heading too in the
    /// group's first row.
    pub(in crate::browser) fn grid_spot(
        &self,
        ix: usize,
        len: usize,
        shape: GridShape,
    ) -> (f32, usize, f32) {
        let group = self.of(ix);
        let place = ix - self.heads[group].at;
        let row = place / shape.across;
        let top = self.tops(len, shape)[group] + shape.head + row as f32 * shape.cell;
        let shows = if row == 0 { top - shape.head } else { top };
        (top, place % shape.across, shows)
    }

    /// The entries in `columns` of the grid's rows of cells that `from..to`
    /// overlaps.
    pub(in crate::browser) fn grid_hits(
        &self,
        len: usize,
        shape: GridShape,
        (from, to): (f32, f32),
        columns: Range<usize>,
    ) -> Vec<usize> {
        let tops = self.tops(len, shape);
        let mut hits = Vec::new();
        for (group, top) in tops.iter().take(self.heads.len()).enumerate() {
            let entries = self.entries(group, len);
            let cells = top + shape.head;
            let rows = entries.len().div_ceil(shape.across);
            for row in span(from - cells, to - cells, shape.cell, rows) {
                let start = entries.start + row * shape.across;
                hits.extend(
                    columns
                        .clone()
                        .map(|column| start + column)
                        .filter(|ix| *ix < entries.end),
                );
            }
        }
        hits
    }

    /// ↑ or ↓ from entry `ix` of the grid: the same column a row away,
    /// across a heading if it has to, or as near it as that row goes.
    pub(in crate::browser) fn grid_step(
        &self,
        ix: usize,
        down: bool,
        len: usize,
        across: usize,
    ) -> usize {
        let group = self.of(ix);
        let entries = self.entries(group, len);
        let (row, column) = ((ix - entries.start) / across, (ix - entries.start) % across);
        let last_row = |entries: &Range<usize>| (entries.len() - 1) / across;
        let at = |entries: Range<usize>, row: usize| {
            (entries.start + row * across + column).min(entries.end - 1)
        };
        // A collapsed group has no rows to land in.
        let shown = |group: &usize| !self.entries(*group, len).is_empty();
        match down {
            true if row < last_row(&entries) => at(entries, row + 1),
            true => match (group + 1..self.heads.len()).find(shown) {
                Some(below) => at(self.entries(below, len), 0),
                None => len - 1,
            },
            false if row > 0 => at(entries, row - 1),
            false => match (0..group).rev().find(shown) {
                Some(above) => {
                    let above = self.entries(above, len);
                    let row = last_row(&above);
                    at(above, row)
                }
                None => 0,
            },
        }
    }
}

/// The cells `step` apart from 0, of `count`, that `from..=to` overlaps.
pub(in crate::browser) fn span(from: f32, to: f32, step: f32, count: usize) -> Range<usize> {
    if to < 0. || count == 0 || step <= 0. {
        return 0..0;
    }
    let first = ((from.max(0.) / step) as usize).min(count);
    let last = ((to / step) as usize).min(count - 1);
    first..(last + 1).max(first)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Days, Months, NaiveTime};
    use monodrive_core::cloud::Availability;
    use std::path::PathBuf;

    fn entry(name: &str, kind: Kind, size: u64, modified: u64) -> Entry {
        Entry {
            path: PathBuf::from("/f").join(name),
            name: name.into(),
            kind,
            size,
            modified,
            availability: Availability::Local,
        }
    }

    fn labels(grouped: &Grouped) -> Vec<&str> {
        grouped
            .heads
            .iter()
            .map(|(_, label)| label.as_ref())
            .collect()
    }

    fn noon(date: NaiveDate) -> u64 {
        let time = date.and_time(NaiveTime::from_hms_opt(12, 0, 0).unwrap());
        time.and_local_timezone(Local).unwrap().timestamp() as u64
    }

    #[test]
    fn dates_group_as_finder_does_newest_first() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let ago = |days| noon(today - Days::new(days));
        let entries = [
            entry("last year", Kind::File, 0, noon(today - Months::new(12))),
            entry("march", Kind::File, 0, noon(today.with_month(3).unwrap())),
            entry("today", Kind::File, 0, ago(0)),
            entry("three weeks", Kind::File, 0, ago(21)),
            entry("yesterday", Kind::File, 0, ago(1)),
            entry("this week", Kind::Dir, 0, ago(5)),
            entry("also today", Kind::File, 0, ago(0)),
            entry("october", Kind::File, 0, ago(60)),
        ];
        let grouped = group(&entries, GroupBy::Modified, today);
        assert_eq!(
            labels(&grouped),
            [
                "Today",
                "Yesterday",
                "Previous 7 Days",
                "Previous 30 Days",
                "October",
                "March",
                "2025",
            ]
        );
        let names: Vec<&str> = grouped.order.iter().map(|&ix| &*entries[ix].name).collect();
        // Within a group, the order the listing came in.
        assert_eq!(&names[..2], ["today", "also today"]);
        assert_eq!(grouped.heads[1].0, 2);
    }

    #[test]
    fn kinds_sizes_and_names_put_folders_and_others_where_finder_does() {
        let entries = [
            entry("zeta.png", Kind::File, 2_000_000_000, 0),
            entry("Notes", Kind::File, 50, 0),
            entry("alpha.PNG", Kind::File, 200_000, 0),
            entry("link", Kind::Link, 0, 0),
            entry("Src", Kind::Dir, 0, 0),
            entry("1st.pdf", Kind::File, 5_000_000, 0),
        ];
        let today = NaiveDate::from_ymd_opt(2026, 12, 9).unwrap();
        let kinds = group(&entries, GroupBy::Kind, today);
        assert_eq!(
            labels(&kinds),
            ["Folders", "Aliases", "Documents", "PDF Files", "PNG Files"]
        );
        let sizes = group(&entries, GroupBy::Size, today);
        assert_eq!(
            labels(&sizes),
            [
                "Folders",
                "Over 1 GB",
                "1 MB to 100 MB",
                "100 KB to 1 MB",
                "Under 100 KB",
                "Other"
            ]
        );
        let names = group(&entries, GroupBy::Name, today);
        assert_eq!(labels(&names), ["#", "A", "L", "N", "S", "Z"]);
    }

    fn heading(label: &str, count: usize) -> Heading {
        Heading {
            label: label.into(),
            count,
            open: true,
        }
    }

    fn sample() -> Groups {
        // Entries 0..3, then 3..4, then 4..9.
        Groups::new([
            (0, heading("A", 3)),
            (3, heading("B", 1)),
            (4, heading("C", 5)),
        ])
    }

    #[test]
    fn list_rows_count_the_headings_between_entries() {
        let groups = sample();
        assert_eq!(groups.row_count(9), 12);
        let rows: Vec<ListRow> = (0..6).map(|row| groups.at(row)).collect();
        assert_eq!(
            rows,
            [
                ListRow::Head(heading("A", 3)),
                ListRow::Row(0),
                ListRow::Row(1),
                ListRow::Row(2),
                ListRow::Head(heading("B", 1)),
                ListRow::Row(3),
            ]
        );
        assert_eq!([0, 3, 4, 8].map(|ix| groups.row_of(ix)), [1, 5, 7, 11]);
        // Rows 3 to 6 hold entries 2 and 3 and the headings around them.
        assert_eq!(groups.rows_in(3..7), 2..4);
        assert!(groups.splits(2, 1) && groups.splits(3, -1));
        assert!(!groups.splits(1, 1) && !groups.splits(5, -1));
    }

    #[test]
    fn grid_keys_and_rectangles_step_across_headings() {
        let groups = sample();
        let shape = GridShape {
            across: 2,
            cell: 100.,
            head: 30.,
        };
        // A: 0 1 / 2 · · B: 3 · · C: 4 5 / 6 7 / 8
        assert_eq!(groups.grid_height(9, shape), 3. * 30. + 6. * 100.);
        let step = |ix, down| groups.grid_step(ix, down, 9, 2);
        assert_eq!(step(1, true), 2);
        assert_eq!(step(2, true), 3);
        assert_eq!(step(3, true), 4);
        assert_eq!(step(5, false), 3);
        assert_eq!(step(3, false), 2);
        assert_eq!(step(8, true), 8);
        assert_eq!(step(1, false), 0);
        // A collapsed group, with no rows, is stepped over.
        let collapsed = Heading {
            open: false,
            ..heading("B", 3)
        };
        let skips = Groups::new([(0, heading("A", 2)), (2, collapsed), (2, heading("C", 2))]);
        assert_eq!(skips.grid_step(1, true, 4, 2), 3);
        assert_eq!(skips.grid_step(2, false, 4, 2), 0);
        assert_eq!(groups.grid_spot(7, 9, shape), (490., 1, 490.));
        assert_eq!(groups.grid_spot(5, 9, shape), (390., 1, 360.));
        // From B's heading into C's first row, in the right column.
        assert_eq!(groups.grid_hits(9, shape, (240., 400.), 1..2), [5]);
        // B's heading still shows its last 10 pt.
        assert_eq!(
            groups.grid_lines(9, shape, 250., 400.),
            [
                (230., GridLine::Head(heading("B", 1))),
                (260., GridLine::Cells(3..4)),
                (360., GridLine::Head(heading("C", 5))),
                (390., GridLine::Cells(4..6)),
            ]
        );
    }
}
