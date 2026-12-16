//! The issue list as metor-ci's table (D102): metor-gpui's [`Table`] over the list's rows, a
//! column per shown property. Group headers are rows of their own whose name sits in the title
//! column, as metor-ci's job table shows its note rows.

use gpui::{AnyElement, App, Context, Hsla, MouseButton, MouseDownEvent, Pixels, WeakEntity, Window, div, prelude::*, px};
use metor_gpui::{Column, ColumnSort, Table, TableDelegate, Theme, theme};

use crate::layout::{Order, Row};
use crate::views::list::{Col, IssueList, ROW_HEIGHT};

/// The table's rows: what the list laid out, read again each frame.
pub struct IssueRows {
    list: WeakEntity<IssueList>,
    rows: Vec<Row>,
    cols: Vec<Col>,
}

impl IssueRows {
    pub fn new(list: WeakEntity<IssueList>) -> Self {
        Self {
            list,
            rows: Vec::new(),
            cols: Vec::new(),
        }
    }
}

/// A cell's box: the table's padding, centered on the row.
fn cell() -> gpui::Div {
    div().size_full().flex().flex_row().items_center().px(px(10.0))
}

impl TableDelegate for IssueRows {
    fn columns(&self) -> Vec<Column> {
        self.cols
            .iter()
            .map(|col| {
                let (name, width) = col.header();
                let column = Column::new(name, width);
                match col {
                    Col::Title => column.flex().min_width(200.0),
                    Col::Mark | Col::Status => column.resizable(false).min_width(width),
                    Col::Priority => column.resizable(false).min_width(width).sortable(),
                    Col::Target | Col::Estimate => column.sortable(),
                    _ => column,
                }
            })
            .collect()
    }

    fn rows_count(&self) -> usize {
        self.rows.len()
    }

    fn row_height(&self) -> Pixels {
        px(ROW_HEIGHT)
    }

    fn before_render(&mut self, cx: &mut Context<Table<Self>>) {
        if let Some(list) = self.list.upgrade() {
            let list = list.read(cx);
            self.rows = list.rows().to_vec();
            self.cols = list.columns(cx);
        }
    }

    /// A group's heading is one cell across the table, as metor-ci's list groups.
    fn spans(&self, row_ix: usize) -> bool {
        matches!(self.rows.get(row_ix), Some(Row::Header { .. }))
    }

    fn row_tint(&self, row_ix: usize, cx: &App) -> Option<Hsla> {
        let list = self.list.upgrade()?;
        let list = list.read(cx);
        let theme = theme(cx);
        let issue = match self.rows.get(row_ix)? {
            Row::Header { .. } => return Some(theme.bg_secondary),
            Row::Item { issue, .. } => issue,
        };
        if list.lit(issue) {
            Some(theme.selection_bg)
        } else if list.marked().contains(issue) {
            Some(Theme::dim(theme.selection_bg, 0.5))
        } else {
            None
        }
    }

    fn render_cell(
        &mut self,
        row_ix: usize,
        col_ix: usize,
        _window: &mut Window,
        cx: &mut Context<Table<Self>>,
    ) -> AnyElement {
        let Some(list) = self.list.upgrade() else {
            return cell().into_any_element();
        };
        let Some(&col) = self.cols.get(col_ix) else {
            return cell().into_any_element();
        };
        let weak = self.list.clone();
        let content = match self.rows.get(row_ix) {
            Some(Row::Header { .. }) => {
                let header = list.read(cx).group_header(row_ix, cx);
                return cell()
                    .id(("group-cell", row_ix))
                    .cursor_pointer()
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |list, cx| list.fold_at(row_ix, cx));
                    })
                    .children(header)
                    .into_any_element();
            }
            Some(Row::Item { issue, depth }) => list.read(cx).cell(col, issue, *depth, cx),
            None => return cell().into_any_element(),
        };
        let menu = weak.clone();
        cell()
            .id(("issue-cell", row_ix * 64 + col_ix))
            .cursor_pointer()
            .on_click(move |event, _, cx| {
                let _ = weak.update(cx, |list, cx| list.click_at(row_ix, event.modifiers(), cx));
            })
            .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
                let _ = menu.update(cx, |list, cx| list.menu_at(row_ix, event.position, cx));
            })
            .child(content)
            .into_any_element()
    }

    fn sort_column(&mut self, col_ix: usize, sort: ColumnSort, cx: &mut Context<Table<Self>>) {
        let Some(&col) = self.cols.get(col_ix) else {
            return;
        };
        let order = match (sort, col) {
            (ColumnSort::Default, _) => Order::Manual,
            (_, Col::Priority) => Order::Priority,
            (_, Col::Target) => Order::Target,
            (_, Col::Estimate) => Order::Estimate,
            _ => return,
        };
        if let Some(list) = self.list.upgrade() {
            list.update(cx, |list, cx| list.set_order(order, cx));
        }
    }
}
