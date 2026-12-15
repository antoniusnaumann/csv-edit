use std::collections::HashSet;

use crate::table::{Position, Table};

#[derive(Default)]
pub struct Axis {
    hidden: HashSet<usize>,
    visible: Vec<usize>,
}

impl Axis {
    pub fn visible(&self) -> &[usize] {
        &self.visible
    }

    pub fn selected(&self, index: usize) -> usize {
        match self.visible.binary_search(&index) {
            Ok(slot) => slot,
            Err(slot) => slot.min(self.visible.len().saturating_sub(1)),
        }
    }

    pub fn gap_before(&self, slot: usize) -> bool {
        let start = if slot == 0 {
            0
        } else {
            self.visible[slot - 1] + 1
        };
        self.visible[slot] > start
    }

    pub fn gap_at_end(&self, total: usize) -> bool {
        self.visible.last().is_some_and(|&index| index + 1 < total)
    }

    pub fn reveal(&mut self, id: usize) -> bool {
        self.hidden.remove(&id)
    }

    pub fn change(
        &mut self,
        index: usize,
        mut ids: impl Iterator<Item = usize>,
        unhide: bool,
    ) -> bool {
        if unhide {
            let start = if self.visible.is_empty() {
                0
            } else {
                index + 1
            };
            for id in ids.skip(start) {
                if self.reveal(id) {
                    return true;
                }
            }
        } else if !self.visible.is_empty()
            && let Some(id) = ids.nth(index)
        {
            return self.hidden.insert(id);
        }
        false
    }

    fn refresh(&mut self, ids: impl Iterator<Item = usize>, index: &mut usize) {
        self.visible.clear();
        self.visible.extend(
            ids.enumerate()
                .filter_map(|(i, id)| (!self.hidden.contains(&id)).then_some(i)),
        );
        if let Some(visible_index) = self.visible.get(self.selected(*index)) {
            *index = *visible_index;
        }
    }
}

#[derive(Default)]
pub struct Visibility {
    pub rows: Axis,
    pub columns: Axis,
}

impl Visibility {
    pub fn refresh(&mut self, table: &Table, pos: &mut Position) {
        self.rows.refresh(table.row_ids(), &mut pos.row);
        self.columns.refresh(table.column_ids(), &mut pos.col);
    }

    pub fn hide_empty(&mut self, table: &Table) {
        let header = table.has_header();
        let mut visible_columns = vec![false; table.width()];
        for &col in self.columns.visible() {
            visible_columns[col] = true;
        }

        let mut filled = vec![false; table.width()];
        for (row, id) in table.row_ids().enumerate() {
            if self.rows.hidden.contains(&id) {
                continue;
            }
            let mut empty = true;
            for (col, value) in table.cells(row).enumerate() {
                if visible_columns[col] && !value.trim().is_empty() {
                    empty = false;
                    if row != 0 || !header {
                        filled[col] = true;
                    }
                }
            }
            if empty {
                self.rows.hidden.insert(id);
            }
        }
        for (col, id) in table.column_ids().enumerate() {
            if visible_columns[col] && !filled[col] {
                self.columns.hidden.insert(id);
            }
        }
    }

    pub fn unhide_all(&mut self) {
        self.rows.hidden.clear();
        self.columns.hidden.clear();
    }
}
