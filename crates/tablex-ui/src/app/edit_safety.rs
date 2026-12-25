//! Review staged values and protect them before a view is replaced.
use eframe::egui::{self, ScrollArea};
use tablex_core::CellValue;
use uuid::Uuid;

use super::table_sql::{self, PendingValue, RowFilter};
use super::{tab_has_staged_edits, Tab, TableMode, TableXApp};

#[derive(Clone)]
pub(super) struct TableViewState {
    mode: TableMode,
    filters: Vec<RowFilter>,
    hidden: Vec<String>,
    sort: Option<String>,
    descending: bool,
    limit: u64,
    offset: u64,
}

impl TableViewState {
    pub(super) fn capture(tab: &Tab) -> Self {
        Self {
            mode: tab.mode,
            filters: tab.applied_filters.clone(),
            hidden: tab.hidden_columns.clone(),
            sort: tab.sort_column.clone(),
            descending: tab.sort_desc,
            limit: tab.limit,
            offset: tab.offset,
        }
    }

    fn restore(&self, tab: &mut Tab) {
        tab.mode = self.mode;
        tab.applied_filters = self.filters.clone();
        tab.hidden_columns = self.hidden.clone();
        tab.sort_column = self.sort.clone();
        tab.sort_desc = self.descending;
        tab.limit = self.limit;
        tab.offset = self.offset;
    }
}

#[derive(Clone)]
pub(super) enum EditAction {
    Reload(TableViewState),
    CloseTab,
    Disconnect(Uuid),
    SwitchDatabase(Uuid, String),
    ClosePane(usize),
    CreateWorkspace(String),
    RestoreWorkspace(tablex_core::SavedWorkspace),
    Quit,
}

pub(super) struct EditGuard {
    pub tab_id: u64,
    pub action: EditAction,
    pub waiting: bool,
}

impl TableXApp {
    pub(super) fn saving_tab(&self, id: u64) -> bool {
        self.commit_requests.values().any(|tab| *tab == id)
    }

    pub(super) fn guard_edit_action(&mut self, index: usize, action: EditAction) -> bool {
        self.flush_grid_edit();
        let Some(tab) = self.tabs.get(index) else {
            return false;
        };
        if !tab_has_staged_edits(tab) && !self.saving_tab(tab.id) {
            return false;
        }
        let id = tab.id;
        if let Some(state) = self.loaded_table_views.get(&id) {
            state.restore(&mut self.tabs[index]);
        }
        // A mode switch may already have stashed Data edits. Restore them to
        // the still-visible Data page while the user makes their choice.
        if self.tabs[index].mode == TableMode::Data {
            if let Some(held) = self.tabs[index].held_edits.take() {
                self.tabs[index].pending = held.pending;
                self.tabs[index].pending_deletes = held.pending_deletes;
                self.tabs[index].pending_inserts = held.pending_inserts;
                self.tabs[index].pending_history = held.pending_history;
                self.tabs[index].restore_held = false;
            }
        }
        if self.tabs[index].mode != TableMode::Data && self.tabs[index].held_edits.is_some() {
            self.tabs[index].mode = TableMode::Data;
            self.tabs[index].restore_held = true;
            self.reload_table(index);
        }
        if self.edit_guard.is_none() {
            self.edit_guard = Some(EditGuard {
                tab_id: id,
                action,
                waiting: false,
            });
        }
        true
    }

    /// Find a dirty tab even when it belongs to a parked split pane.
    pub(super) fn dirty_tab(&mut self, connection: Option<Uuid>) -> Option<usize> {
        self.flush_grid_edit();
        let matches = |tab: &Tab| {
            connection.is_none_or(|id| tab.connection_id == Some(id)) && tab_has_staged_edits(tab)
        };
        if let Some(index) = self.tabs.iter().position(matches) {
            return Some(index);
        }
        for pane in 0..self.panes.len() {
            if pane == self.panes.active() {
                continue;
            }
            if let Some(index) = self.panes.parked_items(pane).0.iter().position(matches) {
                self.panes.focus(pane, &mut self.tabs, &mut self.active_tab);
                self.active_tab = index;
                return Some(index);
            }
        }
        None
    }

    fn focus_edit_tab(&mut self, id: u64) -> Option<usize> {
        if let Some(index) = self.tabs.iter().position(|tab| tab.id == id) {
            self.active_tab = index;
            return Some(index);
        }
        for pane in 0..self.panes.len() {
            if let Some(index) = self
                .panes
                .parked_items(pane)
                .0
                .iter()
                .position(|tab| tab.id == id)
            {
                self.panes.focus(pane, &mut self.tabs, &mut self.active_tab);
                self.active_tab = index;
                return Some(index);
            }
        }
        None
    }

    fn continue_edit_action(&mut self, guard: EditGuard) {
        let Some(index) = self.focus_edit_tab(guard.tab_id) else {
            return;
        };
        match guard.action {
            EditAction::Reload(state) => {
                state.restore(&mut self.tabs[index]);
                self.reload_table(index);
            }
            EditAction::CloseTab => self.close_tab(index),
            EditAction::Disconnect(id) => self.disconnect_id(id),
            EditAction::SwitchDatabase(id, database) => self.switch_database(id, database),
            EditAction::ClosePane(pane) => self.close_pane_at(pane),
            EditAction::CreateWorkspace(name) => self.create_workspace(name),
            EditAction::RestoreWorkspace(saved) => self.begin_restore(saved),
            EditAction::Quit => {
                if let Some(index) = self.dirty_tab(None) {
                    self.guard_edit_action(index, EditAction::Quit);
                } else {
                    self.allow_close = true;
                    self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    pub(super) fn show_edit_safety(&mut self) {
        if self.ctx.input(|input| input.viewport().close_requested()) && !self.allow_close {
            if let Some(index) = self.dirty_tab(None) {
                self.ctx
                    .send_viewport_cmd(egui::ViewportCommand::CancelClose);
                self.guard_edit_action(index, EditAction::Quit);
            }
        }
        if let Some(guard) = self.edit_guard.as_ref() {
            let id = guard.tab_id;
            let waiting = guard.waiting;
            let Some(index) = self.focus_edit_tab(id) else {
                self.edit_guard = None;
                return;
            };
            let saving = self.saving_tab(id) || self.tabs[index].loading;
            if waiting && !saving {
                if !tab_has_staged_edits(&self.tabs[index]) {
                    let guard = self.edit_guard.take().unwrap();
                    self.continue_edit_action(guard);
                    return;
                }
                self.edit_guard.as_mut().unwrap().waiting = false;
            }
            let title = self.tabs[index].title.clone();
            let mut choice = 0;
            egui::Modal::new(egui::Id::unique("protect-table-edits")).show(&self.ctx, |ui| {
                ui.set_max_width(460.0);
                ui.heading("Keep your changes?");
                ui.label(format!(
                    "{title} has unapplied changes. Apply or discard them before continuing."
                ));
                if saving {
                    ui.spinner();
                    ui.label("Waiting for the database…");
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Cancel").clicked() {
                        choice = 1;
                    }
                    if ui
                        .add_enabled(!saving, egui::Button::new("Discard and continue"))
                        .clicked()
                    {
                        choice = 2;
                    }
                    if ui
                        .add_enabled(
                            !saving && !self.read_only,
                            egui::Button::new("Apply and continue"),
                        )
                        .clicked()
                    {
                        choice = 3;
                    }
                });
            });
            if self
                .ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
            {
                choice = 1;
            }
            match choice {
                1 => self.edit_guard = None,
                2 => {
                    let guard = self.edit_guard.take().unwrap();
                    self.discard_table_edits();
                    self.continue_edit_action(guard);
                }
                3 => {
                    self.commit_table_edits();
                    if self.saving_tab(id) {
                        self.edit_guard.as_mut().unwrap().waiting = true;
                    }
                }
                _ => {}
            }
            return;
        }
        let Some(id) = self.review_changes else {
            return;
        };
        let Some(index) = self.focus_edit_tab(id) else {
            self.review_changes = None;
            return;
        };
        let tab = &self.tabs[index];
        let mut close = false;
        let mut apply = false;
        let mut discard = false;
        let saving = self.saving_tab(id);
        egui::Modal::new(egui::Id::unique("review-table-edits")).show(&self.ctx, |ui| {
            ui.set_width(560.0_f32.min((self.ctx.content_rect().width() - 48.0).max(260.0)));
            ui.heading(format!("Changes to {}", tab.title));
            ui.label("These changes have not been applied to the database");
            ui.add_space(12.0);
            ScrollArea::vertical()
                .max_height((self.ctx.content_rect().height() * 0.5).min(420.0))
                .show(ui, |ui| {
                    let mut rows: Vec<_> = tab.pending.iter().collect();
                    rows.sort_by_key(|(row, _)| **row);
                    for (row, cells) in rows {
                        if tab.pending_deletes.contains(row) {
                            continue;
                        }
                        ui.strong(format!("Update row {}", row + 1));
                        let mut cells: Vec<_> = cells.iter().collect();
                        cells.sort_by_key(|(name, _)| *name);
                        for (name, value) in cells {
                            let original = tab.result.as_ref().and_then(|set| {
                                let col = set.columns.iter().position(|col| col.name == *name)?;
                                set.rows.get(*row)?.get(col)
                            });
                            ui.label(name);
                            ui.label(format!(
                                "Before: {}",
                                original
                                    .map(review_cell)
                                    .unwrap_or_else(|| "Unavailable".into())
                            ));
                            ui.label(format!("After: {}", review_pending(value)));
                            ui.add_space(8.0);
                        }
                    }
                    let mut deletes: Vec<_> = tab.pending_deletes.iter().collect();
                    deletes.sort_unstable();
                    for row in deletes {
                        ui.strong(format!("Delete row {}", row + 1));
                    }
                    for (i, insert) in tab.pending_inserts.iter().enumerate() {
                        ui.strong(format!("Insert row {}", i + 1));
                        let mut cells: Vec<_> = insert.iter().collect();
                        cells.sort_by_key(|(name, _)| *name);
                        if cells.is_empty() {
                            ui.label("Use database defaults");
                        }
                        for (name, value) in cells {
                            ui.label(format!("{name}: {}", review_pending(value)));
                        }
                    }
                });
            ui.separator();
            ui.horizontal(|ui| {
                if ui.button("Back to table").clicked() {
                    close = true;
                }
                if ui
                    .add_enabled(!saving, egui::Button::new("Discard changes"))
                    .clicked()
                {
                    discard = true;
                }
                if ui
                    .add_enabled(
                        !saving && !self.read_only,
                        egui::Button::new("Apply changes"),
                    )
                    .clicked()
                {
                    apply = true;
                }
            });
        });
        if close
            || self
                .ctx
                .input_mut(|input| input.consume_key(egui::Modifiers::NONE, egui::Key::Escape))
        {
            self.review_changes = None;
        }
        if discard {
            self.discard_table_edits();
            self.review_changes = None;
        }
        if apply {
            self.commit_table_edits();
            self.review_changes = None;
        }
    }
}

fn review_cell(value: &CellValue) -> String {
    match value {
        CellValue::Null => "NULL".into(),
        CellValue::Text(text) if text.is_empty() => "Empty string".into(),
        CellValue::Text(text) => text.clone(),
    }
}

fn review_pending(value: &PendingValue) -> String {
    match value {
        PendingValue::Null => "NULL".into(),
        PendingValue::Text(text) if text.is_empty() => "Empty string".into(),
        _ => table_sql::pending_display(value),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dirty_app() -> TableXApp {
        let mut app = TableXApp::for_test(egui::Context::default());
        app.new_query();
        app.tabs[0].kind = super::super::TabKind::Table;
        app.tabs[0].pending_inserts.push(Default::default());
        app
    }

    #[test]
    fn reload_guard_restores_loaded_page_without_losing_draft() {
        let mut app = dirty_app();
        let id = app.tabs[0].id;
        app.loaded_table_views.insert(id, TableViewState::capture(&app.tabs[0]));
        app.tabs[0].offset = 300;
        let desired = TableViewState::capture(&app.tabs[0]);
        assert!(app.guard_edit_action(0, EditAction::Reload(desired)));
        assert_eq!(app.tabs[0].offset, 0);
        assert_eq!(app.tabs[0].pending_inserts.len(), 1);
        match &app.edit_guard.as_ref().unwrap().action {
            EditAction::Reload(view) => assert_eq!(view.offset, 300),
            _ => panic!("expected deferred reload"),
        }
    }

    #[test]
    fn bulk_close_stops_at_dirty_tab() {
        let mut app = dirty_app();
        app.close_all_tabs();
        assert_eq!(app.tabs.len(), 1);
        assert!(app.edit_guard.is_some());
        assert_eq!(app.tabs[0].pending_inserts.len(), 1);
    }

    #[test]
    fn dirty_tab_in_another_pane_is_protected() {
        let mut app = dirty_app();
        let dirty_id = app.tabs[0].id;
        let pane = app.panes.insert_after_active();
        app.panes.focus(pane, &mut app.tabs, &mut app.active_tab);
        app.new_query();
        let index = app.dirty_tab(None).expect("parked draft");
        assert_eq!(app.tabs[index].id, dirty_id);
    }

    #[test]
    fn review_distinguishes_null_empty_and_default() {
        assert_eq!(review_pending(&PendingValue::Null), "NULL");
        assert_eq!(review_pending(&PendingValue::Text(String::new())), "Empty string");
        assert_eq!(review_pending(&PendingValue::Default), "DEFAULT");
        assert_eq!(review_cell(&CellValue::Null), "NULL");
    }
}
