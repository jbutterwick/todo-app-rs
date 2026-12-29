use crate::item::{CheckItem, Item, Status};
use crate::recur::rule::{Freq, NWeekday, Recurrence};
use crate::recur::series::{Override, RecurringSeries, Snapshot};
use crate::recur::store::SeriesStore;
use crate::theme::{load_themes, Theme};
use crate::todo::Todo;
use chrono::{Datelike, Days, Local, Months, NaiveDate, Weekday};
use ratatui::crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::widgets::ListState;

pub const HELP_TEXT: &str = "\
 Enter          open checklist
 j / k  ↓ / ↑   move          a / +   add
 g / G          top / bottom  e       edit
 x / Space      toggle done   D       due date
 o              undo (open)   > / <   priority +/-
 @              ongoing       r / -   remove
 ~              obsolete      s       sort
 i              question      f       cycle filter
 c / Esc        calendar      t       theme
 R              repeat todo   q       quit (saves)
 h / F1         this help";

pub const CHECKLIST_HELP: &str = "\
 Esc            back          a / +   add
 j / k  ↓ / ↑   move          e       edit
 g / G          top / bottom  r / -   remove
 x / Space      toggle done   q       quit (saves)
 o open   @ ongoing   ~ obsolete   i question";

pub const CALENDAR_HINT: &str =
	"←→/↑↓ move · [ ] month · j/k item · Enter checklist · c/Esc list · a add · R repeat · h help";
const LIST_HINT: &str = "undated todos · Enter checklist · c/Esc calendar · h help";

#[derive(Clone, Copy)]
pub enum Mode {
	Normal,
	Checklist(usize), // real parent index in todo.item_vec
	Add,
	Edit,
	DatePicker,
	Help,
	ConfirmRemove,
	Calendar,
	Theme,
	Recurrence,  // create/edit a recurring rule (builder + raw field)
	RecurRemove, // submenu: skip / this-and-future / whole series
}

/// State for the recurrence builder popup. `edit` is set when editing an
/// existing series this-and-future at a given occurrence date.
pub struct RecurBuilder {
	pub title: String,
	pub priority: i8,
	pub freq: Freq,
	pub interval: u32,
	pub weekday: Weekday,
	pub until: String,
	pub raw: String,
	pub field: usize, // 0=title 1=freq 2=interval 3=weekday 4=until 5=raw
	pub anchor: NaiveDate,
	pub edit: Option<(u64, NaiveDate)>, // editing an existing series this-and-future
	pub from_item: Option<usize>,       // converting a one-off item (removed on commit)
	pub error: String,
}

pub const RECUR_FIELDS: usize = 6;

impl RecurBuilder {
	fn create(anchor: NaiveDate) -> Self {
		Self {
			title: String::new(),
			priority: 0,
			freq: Freq::Weekly,
			interval: 1,
			weekday: anchor.weekday(),
			until: String::new(),
			raw: String::new(),
			field: 0,
			anchor,
			edit: None,
			from_item: None,
			error: String::new(),
		}
	}

	fn edit_series(s: &RecurringSeries, date: NaiveDate) -> Self {
		Self {
			title: s.title.clone(),
			priority: s.priority,
			freq: s.rule.freq,
			interval: s.rule.interval,
			weekday: s.rule.by_day.first().map_or(s.anchor.weekday(), |n| n.weekday),
			until: s.rule.until.map(|d| d.format("%Y-%m-%d").to_string()).unwrap_or_default(),
			raw: s.rule.to_rrule(),
			field: 0,
			anchor: s.anchor,
			edit: Some((s.id, date)),
			from_item: None,
			error: String::new(),
		}
	}

	/// Assemble a Recurrence from the builder. The raw field wins when non-empty.
	pub fn to_rule(&self) -> Result<Recurrence, String> {
		if !self.raw.trim().is_empty() {
			return Recurrence::from_rrule(self.raw.trim()).map_err(|e| format!("{e:?}"));
		}
		let mut rule = Recurrence {
			freq: self.freq,
			interval: self.interval.max(1),
			..Recurrence::default()
		};
		if matches!(self.freq, Freq::Weekly) {
			rule.by_day = vec![NWeekday {
				ord: None,
				weekday: self.weekday,
			}];
		}
		let u = self.until.trim();
		if !u.is_empty() {
			match crate::item::Item::parse_dates(u) {
				Some(d) => rule.until = Some(d),
				None => return Err(format!("bad until date: {u}")),
			}
		}
		Ok(rule)
	}
}

/// One row shown on a calendar day: a concrete dated item, or a computed
/// occurrence of a recurring series.
#[derive(Clone, Copy)]
pub enum DayEntry {
	Item(usize),
	Recurring { series_id: u64, date: NaiveDate },
}

pub struct App {
	pub todo: Todo,
	pub mode: Mode,
	pub list_state: ListState,
	pub checklist_state: ListState,
	pub input: String,
	pub filter: Option<Status>,
	pub status_msg: String,
	pub should_quit: bool,
	pub cursor: NaiveDate,    // calendar day cursor
	pub due_selected: usize,  // selection within the calendar's due-items list
	pub themes: Vec<Theme>,   // available themes (>= 1)
	pub theme_idx: usize,     // currently applied theme
	pub pick_cursor: NaiveDate, // date-picker calendar cursor
	pub pick_text_focus: bool, // date picker: text field focused (vs calendar)
	pub store: SeriesStore,   // recurring series (sidecar todo.recur.toml)
	pub builder: Option<RecurBuilder>, // active recurrence builder
	popup_return: Mode,       // mode to restore when a popup closes
	target: Option<usize>,                // todo or checklist entry index for the current popup
	rec_target: Option<(u64, NaiveDate)>, // series + date a recurring Edit/Remove acts on
	add_due: Option<NaiveDate>, // due date stamped onto a newly added item
	theme_saved: usize,       // theme to revert to if the picker is cancelled
}

impl App {
	pub fn new(todo: Todo) -> Self {
		let mut list_state = ListState::default();
		if !todo.item_vec.is_empty() {
			list_state.select(Some(0));
		}
		let store = SeriesStore::load(&todo.file_path);
		Self {
			todo,
			store,
			mode: Mode::Calendar, // calendar is the home view
			list_state,
			checklist_state: ListState::default(),
			input: String::new(),
			filter: None,
			status_msg: String::from(CALENDAR_HINT),
			should_quit: false,
			cursor: Local::now().date_naive(),
			due_selected: 0,
			themes: load_themes(),
			theme_idx: 0,
			pick_cursor: Local::now().date_naive(),
			pick_text_focus: true,
			builder: None,
			popup_return: Mode::Normal,
			target: None,
			rec_target: None,
			add_due: None,
			theme_saved: 0,
		}
	}

	pub fn theme(&self) -> &Theme {
		&self.themes[self.theme_idx]
	}

	/// The active view behind any open popup.
	pub fn view(&self) -> Mode {
		match self.mode {
			Mode::Normal | Mode::Calendar | Mode::Checklist(_) => self.mode,
			_ => self.popup_return,
		}
	}

	pub fn items_due_on(&self, date: NaiveDate) -> Vec<usize> {
		self.todo
			.item_vec
			.iter()
			.enumerate()
			.filter(|(_, it)| it.due_date == Some(date))
			.map(|(i, _)| i)
			.collect()
	}

	/// All rows shown on `date`: concrete dated items, then recurring occurrences.
	pub fn entries_on(&self, date: NaiveDate) -> Vec<DayEntry> {
		let mut out: Vec<DayEntry> = self
			.items_due_on(date)
			.into_iter()
			.map(DayEntry::Item)
			.collect();
		for s in &self.store.series {
			if s.occurs_on(date) {
				out.push(DayEntry::Recurring {
					series_id: s.id,
					date,
				});
			}
		}
		out
	}

	// ---- filter <-> real index mapping (item_vec stays canonical) ----

	/// Indices shown in the list view: only undated todos (dated ones live in the
	/// calendar), narrowed by the optional status filter.
	pub fn visible_indices(&self) -> Vec<usize> {
		self.todo
			.item_vec
			.iter()
			.enumerate()
			.filter(|(_, it)| it.due_date.is_none())
			.filter(|(_, it)| self.filter.as_ref().is_none_or(|f| &it.state == f))
			.map(|(i, _)| i)
			.collect()
	}

	fn selected_real(&self) -> Option<usize> {
		let vis = self.visible_indices();
		self.list_state.selected().and_then(|i| vis.get(i).copied())
	}

	fn clamp_selection(&mut self) {
		let len = self.visible_indices().len();
		if len == 0 {
			self.list_state.select(None);
		} else {
			let i = self.list_state.selected().unwrap_or(0).min(len - 1);
			self.list_state.select(Some(i));
		}
	}

	fn save(&mut self) {
		if let Err(e) = self.todo.save_to_file() {
			self.status_msg = e;
		}
		if let Err(e) = self.store.save() {
			self.status_msg = e;
		}
	}

	// ---- navigation ----

	fn move_by(&mut self, delta: isize) {
		let len = self.visible_indices().len();
		if len == 0 {
			return;
		}
		let cur = self.list_state.selected().unwrap_or(0) as isize;
		let next = (cur + delta).clamp(0, len as isize - 1);
		self.list_state.select(Some(next as usize));
	}

	fn jump(&mut self, to_end: bool) {
		let len = self.visible_indices().len();
		if len == 0 {
			return;
		}
		self.list_state.select(Some(if to_end { len - 1 } else { 0 }));
	}

	// ---- key routing ----

	pub fn handle_key(&mut self, key: KeyEvent) {
		if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
			self.quit();
			return;
		}
		match self.mode {
			Mode::Normal => self.handle_normal(key),
			Mode::Checklist(parent) => self.handle_checklist(parent, key),
			Mode::Add | Mode::Edit => self.handle_text_input(key),
			Mode::DatePicker => self.handle_datepicker(key),
			Mode::Help => self.mode = self.popup_return, // any key closes, back to origin
			Mode::ConfirmRemove => self.handle_confirm(key),
			Mode::Calendar => self.handle_calendar(key),
			Mode::Theme => self.handle_theme(key),
			Mode::Recurrence => self.handle_recurrence(key),
			Mode::RecurRemove => self.handle_recur_remove(key),
		}
	}

	fn handle_normal(&mut self, key: KeyEvent) {
		match key.code {
			KeyCode::Char('q') => self.quit(),
			KeyCode::Enter => {
				if let Some(i) = self.selected_real() {
					self.open_checklist(i);
				}
			}
			KeyCode::Char('j') | KeyCode::Down => self.move_by(1),
			KeyCode::Char('k') | KeyCode::Up => self.move_by(-1),
			KeyCode::Char('g') | KeyCode::Home => self.jump(false),
			KeyCode::Char('G') | KeyCode::End => self.jump(true),
			KeyCode::Char('x') | KeyCode::Char(' ') => self.mutate(|t, i| t.toggle_done(i)),
			KeyCode::Char('o') => self.mutate(|t, i| t.set_status(i, Status::Open)),
			KeyCode::Char('@') => self.mutate(|t, i| t.set_status(i, Status::Ongoing)),
			KeyCode::Char('~') => self.mutate(|t, i| t.set_status(i, Status::Obsolete)),
			KeyCode::Char('i') => self.mutate(|t, i| t.set_status(i, Status::InQuestion)),
			KeyCode::Char('>') => self.mutate(|t, i| t.adjust_priority(i, 1)),
			KeyCode::Char('<') => self.mutate(|t, i| t.adjust_priority(i, -1)),
			KeyCode::Char('s') => {
				self.todo.sort();
				self.clamp_selection();
				self.save();
			}
			KeyCode::Char('f') => self.cycle_filter(),
			KeyCode::Char('c') | KeyCode::Esc => {
				self.mode = Mode::Calendar;
				self.due_selected = 0;
				self.status_msg = String::from(CALENDAR_HINT);
			}
			KeyCode::Char('t') => {
				self.theme_saved = self.theme_idx;
				self.mode = Mode::Theme;
				self.status_msg = String::from("j/k preview · Enter keep · Esc cancel");
			}
			KeyCode::Char('a') | KeyCode::Char('+') => self.open_add(None),
			KeyCode::Char('e') => {
				if let Some(i) = self.selected_real() {
					self.open_edit(i);
				}
			}
			KeyCode::Char('D') => {
				if let Some(i) = self.selected_real() {
					self.open_due_date(i);
				}
			}
			KeyCode::Char('r') | KeyCode::Char('-') => {
				if let Some(i) = self.selected_real() {
					self.open_confirm_remove(i);
				}
			}
			KeyCode::Char('h') | KeyCode::F(1) => self.open_help(),
			_ => {}
		}
	}

	fn open_checklist(&mut self, parent: usize) {
		let entries = &self.todo.item_vec[parent].checklist;
		self.checklist_state =
			ListState::default().with_selected((!entries.is_empty()).then_some(0));
		self.mode = Mode::Checklist(parent);
		self.status_msg =
			"Esc back · a add · x toggle · e edit · r remove · j/k move · h help".into();
	}

	fn handle_checklist(&mut self, parent: usize, key: KeyEvent) {
		let item = &mut self.todo.item_vec[parent];
		match key.code {
			KeyCode::Esc => {
				if item.due_date.is_some() {
					self.mode = Mode::Calendar;
					self.status_msg = CALENDAR_HINT.into();
				} else {
					self.mode = Mode::Normal;
					self.status_msg = LIST_HINT.into();
				}
				return;
			}
			KeyCode::Char('q') => return self.quit(),
			KeyCode::Char('h') | KeyCode::F(1) => return self.open_help(),
			KeyCode::Char('a' | '+') => return self.open_add(None),
			_ => {}
		}

		let selection = &mut self.checklist_state;
		let Some(i) = selection.selected() else {
			return;
		};
		let last = item.checklist.len() - 1;
		match key.code {
			KeyCode::Char('j') | KeyCode::Down => selection.select(Some((i + 1).min(last))),
			KeyCode::Char('k') | KeyCode::Up => selection.select(Some(i.saturating_sub(1))),
			KeyCode::Char('g') | KeyCode::Home => selection.select(Some(0)),
			KeyCode::Char('G') | KeyCode::End => selection.select(Some(last)),
			KeyCode::Char('e') => self.open_edit(i),
			KeyCode::Char('r' | '-') => self.open_confirm_remove(i),
			code => {
				let state = &mut item.checklist[i].state;
				match code {
					KeyCode::Char('x' | ' ') => state.toggle_done(),
					KeyCode::Char('o') => *state = Status::Open,
					KeyCode::Char('@') => *state = Status::Ongoing,
					KeyCode::Char('~') => *state = Status::Obsolete,
					KeyCode::Char('i') => *state = Status::InQuestion,
					_ => return,
				}
				self.save();
			}
		}
	}

	fn handle_text_input(&mut self, key: KeyEvent) {
		match key.code {
			KeyCode::Esc => self.close_popup(),
			// in Add, Tab turns the in-progress todo into a repeating one
			KeyCode::Tab
				if matches!(self.mode, Mode::Add)
					&& !matches!(self.popup_return, Mode::Checklist(_)) =>
			{
				self.add_to_builder()
			}
			KeyCode::Backspace => {
				self.input.pop();
			}
			KeyCode::Char(c) => self.input.push(c),
			KeyCode::Enter => self.commit_input(),
			_ => {}
		}
	}

	/// Hand the Add popup's text off to the recurrence builder as the title.
	fn add_to_builder(&mut self) {
		let anchor = self.add_due.unwrap_or_else(|| Local::now().date_naive());
		let mut b = RecurBuilder::create(anchor);
		b.title = self.input.trim().to_string();
		b.field = 1; // title is filled; focus the frequency
		self.builder = Some(b);
		self.input.clear();
		self.add_due = None;
		self.mode = Mode::Recurrence; // popup_return preserved from open_add
	}

	pub fn removing_checklist(&self) -> bool {
		!matches!(self.popup_return, Mode::Checklist(_))
			&& self
				.target
				.is_some_and(|i| !self.todo.item_vec[i].checklist.is_empty())
	}

	fn handle_confirm(&mut self, key: KeyEvent) {
		if matches!(key.code, KeyCode::Char('y')) {
			if let Some(i) = self.target {
				if let Mode::Checklist(parent) = self.popup_return {
					let entries = &mut self.todo.item_vec[parent].checklist;
					entries.remove(i);
					self.checklist_state
						.select(entries.len().checked_sub(1).map(|last| i.min(last)));
				} else {
					self.todo.remove(i);
					self.clamp_selection();
					self.clamp_due();
				}
				self.save();
			}
		}
		self.target = None;
		self.mode = self.popup_return;
	}

	fn handle_calendar(&mut self, key: KeyEvent) {
		match key.code {
			KeyCode::Char('q') => self.quit(),
			KeyCode::Esc | KeyCode::Char('c') => {
				self.mode = Mode::Normal;
				self.clamp_selection();
				self.status_msg = LIST_HINT.into();
			}
			// arrow keys move the calendar day cursor
			KeyCode::Left => self.shift_days(-1),
			KeyCode::Right => self.shift_days(1),
			KeyCode::Up => self.shift_days(-7),
			KeyCode::Down => self.shift_days(7),
			KeyCode::Char('[') => self.shift_months(false),
			KeyCode::Char(']') => self.shift_months(true),
			// j/k move the selection within the due-items list
			KeyCode::Char('j') => self.move_due(1),
			KeyCode::Char('k') => self.move_due(-1),
			// add a todo due on the cursor date
			KeyCode::Char('a') | KeyCode::Char('+') => self.open_add(Some(self.cursor)),
			// everything below acts on the selected entry — same keys as the list view
			KeyCode::Enter => match self.due_entry() {
				Some(DayEntry::Item(i)) => self.open_checklist(i),
				Some(DayEntry::Recurring { .. }) => {
					self.status_msg = "Checklists are only available on one-off todos.".into();
				}
				None => {}
			},
			KeyCode::Char('e') => self.edit_due(),
			KeyCode::Char('R') => self.open_builder(),
			KeyCode::Char('D') => {
				if let Some(i) = self.due_item() {
					self.open_due_date(i);
				}
			}
			KeyCode::Char('r') | KeyCode::Char('-') => self.remove_due(),
			KeyCode::Char('x') | KeyCode::Char(' ') => self.toggle_due_done(),
			KeyCode::Char('o') => self.set_due_status(Status::Open),
			KeyCode::Char('@') => self.set_due_status(Status::Ongoing),
			KeyCode::Char('~') => self.set_due_status(Status::Obsolete),
			KeyCode::Char('i') => self.set_due_status(Status::InQuestion),
			KeyCode::Char('>') => self.mutate_due(|t, i| t.adjust_priority(i, 1)),
			KeyCode::Char('<') => self.mutate_due(|t, i| t.adjust_priority(i, -1)),
			KeyCode::Char('s') => {
				self.todo.sort();
				self.clamp_due();
				self.save();
			}
			KeyCode::Char('h') | KeyCode::F(1) => self.open_help(),
			_ => {}
		}
	}

	fn due_entry(&self) -> Option<DayEntry> {
		self.entries_on(self.cursor).get(self.due_selected).copied()
	}

	/// The selected entry's item index, if it is a concrete item (not recurring).
	fn due_item(&self) -> Option<usize> {
		match self.due_entry() {
			Some(DayEntry::Item(i)) => Some(i),
			_ => None,
		}
	}

	/// Mutate the selected due item, then clamp the due selection + save.
	/// (Concrete items only — recurring entries are handled by the methods below.)
	fn mutate_due(&mut self, f: impl FnOnce(&mut Todo, usize)) {
		if let Some(i) = self.due_item() {
			f(&mut self.todo, i);
			self.clamp_due();
			self.save();
		}
	}

	/// Toggle done on the selected entry (item: Checked<->Open; recurring: a
	/// frozen Done override on that date <-> cleared).
	fn toggle_due_done(&mut self) {
		match self.due_entry() {
			Some(DayEntry::Item(i)) => self.todo.toggle_done(i),
			Some(DayEntry::Recurring { series_id, date }) => {
				if let Some(s) = self.store.get_mut(series_id) {
					if matches!(s.overrides.get(&date), Some(Override::Done(_))) {
						s.clear_override(date);
					} else {
						let snap = Snapshot {
							title: s.title.clone(),
							priority: s.priority,
							state: Status::Checked,
						};
						s.set_override(date, Override::Done(snap));
					}
				}
			}
			None => return,
		}
		self.clamp_due();
		self.save();
	}

	/// Set a status on the selected entry. For a recurring occurrence this is a
	/// dated override: Open clears it, Checked/Obsolete freeze a snapshot, others
	/// are a plain state override (still follow the series title).
	fn set_due_status(&mut self, status: Status) {
		match self.due_entry() {
			Some(DayEntry::Item(i)) => self.todo.set_status(i, status),
			Some(DayEntry::Recurring { series_id, date }) => {
				if let Some(s) = self.store.get_mut(series_id) {
					match status {
						Status::Open => s.clear_override(date),
						Status::Checked | Status::Obsolete => {
							let snap = Snapshot {
								title: s.title.clone(),
								priority: s.priority,
								state: status,
							};
							s.set_override(date, Override::Done(snap));
						}
						other => s.set_override(date, Override::State(other)),
					}
				}
			}
			None => return,
		}
		self.clamp_due();
		self.save();
	}

	/// Remove the selected entry: a concrete item opens the y/n confirm; a
	/// recurring occurrence opens the skip / this-and-future / series submenu.
	fn remove_due(&mut self) {
		match self.due_entry() {
			Some(DayEntry::Item(i)) => self.open_confirm_remove(i),
			Some(DayEntry::Recurring { series_id, date }) => {
				self.rec_target = Some((series_id, date));
				self.popup_return = self.mode;
				self.mode = Mode::RecurRemove;
			}
			None => {}
		}
	}

	/// Edit the selected entry's title. A recurring occurrence edits the series
	/// this-and-future (committing the title splits the series at this date).
	fn edit_due(&mut self) {
		match self.due_entry() {
			Some(DayEntry::Item(i)) => self.open_edit(i),
			Some(DayEntry::Recurring { series_id, date }) => {
				if let Some(s) = self.store.get(series_id) {
					self.input = s.title.clone();
					self.rec_target = Some((series_id, date));
					self.popup_return = self.mode;
					self.mode = Mode::Edit;
				}
			}
			None => {}
		}
	}

	fn open_builder(&mut self) {
		let builder = match self.due_entry() {
			Some(DayEntry::Recurring { series_id, date }) => self
				.store
				.get(series_id)
				.map(|s| RecurBuilder::edit_series(s, date))
				.unwrap_or_else(|| RecurBuilder::create(self.cursor)),
			// a selected one-off item: pre-fill from it and convert it on commit
			Some(DayEntry::Item(i)) => {
				let item = &self.todo.item_vec[i];
				if !item.checklist.is_empty() {
					self.status_msg =
						"Can't repeat a todo with a checklist. Enter to view it.".into();
					return;
				}
				let mut b = RecurBuilder::create(item.due_date.unwrap_or(self.cursor));
				b.title = item.description.clone();
				b.priority = item.priority;
				b.from_item = Some(i);
				b
			}
			None => RecurBuilder::create(self.cursor),
		};
		self.builder = Some(builder);
		self.popup_return = self.mode;
		self.mode = Mode::Recurrence;
	}

	fn handle_recur_remove(&mut self, key: KeyEvent) {
		let Some((sid, date)) = self.rec_target else {
			self.mode = self.popup_return;
			return;
		};
		let acted = match key.code {
			KeyCode::Char('s') => {
				if let Some(s) = self.store.get_mut(sid) {
					s.skip(date);
				}
				true
			}
			KeyCode::Char('f') => {
				if let Some(s) = self.store.get_mut(sid) {
					s.truncate_before(date);
				}
				true
			}
			KeyCode::Char('d') => {
				self.store.remove(sid);
				true
			}
			_ => false,
		};
		if acted {
			self.clamp_due();
			self.save();
		}
		self.rec_target = None;
		self.mode = self.popup_return;
	}

	fn handle_recurrence(&mut self, key: KeyEvent) {
		let Some(b) = self.builder.as_mut() else {
			self.mode = self.popup_return;
			return;
		};
		match key.code {
			KeyCode::Esc => {
				self.builder = None;
				self.mode = self.popup_return;
			}
			// Tab / Shift-Tab and Down / Up all move between fields
			KeyCode::Tab | KeyCode::Down => b.field = (b.field + 1) % RECUR_FIELDS,
			KeyCode::BackTab | KeyCode::Up => b.field = (b.field + RECUR_FIELDS - 1) % RECUR_FIELDS,
			KeyCode::Enter => self.commit_builder(),
			// Left / Right change the focused field's value
			KeyCode::Left | KeyCode::Right => {
				let fwd = key.code == KeyCode::Right;
				match b.field {
					1 => b.freq = cycle_freq(b.freq, fwd),
					2 => b.interval = if fwd { b.interval + 1 } else { b.interval.saturating_sub(1).max(1) },
					3 => b.weekday = if fwd { b.weekday.succ() } else { b.weekday.pred() },
					_ => {}
				}
			}
			KeyCode::Backspace => match b.field {
				0 => {
					b.title.pop();
				}
				4 => {
					b.until.pop();
				}
				5 => {
					b.raw.pop();
				}
				_ => {}
			},
			KeyCode::Char(c) => match b.field {
				0 => b.title.push(c),
				2 if c.is_ascii_digit() => {
					b.interval = format!("{}{c}", b.interval).parse().unwrap_or(b.interval).max(1)
				}
				4 => b.until.push(c),
				5 => b.raw.push(c),
				_ => {}
			},
			_ => {}
		}
	}

	fn commit_builder(&mut self) {
		let Some(b) = self.builder.as_ref() else { return };
		let rule = match b.to_rule() {
			Ok(r) => r,
			Err(e) => {
				if let Some(b) = self.builder.as_mut() {
					b.error = e;
				}
				return;
			}
		};
		let title = b.title.trim().to_string();
		let title = if title.is_empty() {
			String::from("recurring todo")
		} else {
			title
		};
		let edit = b.edit;
		let from_item = b.from_item;
		let priority = b.priority;
		let anchor = b.anchor;
		match edit {
			Some((sid, date)) => {
				if let Some(new_id) = self.store.split(sid, date) {
					if let Some(s) = self.store.get_mut(new_id) {
						s.title = title;
						s.rule = rule;
					}
				}
			}
			None => {
				self.store.add(title, priority, rule, anchor);
				if let Some(i) = from_item {
					self.todo.remove(i); // converted: drop the one-off item
					self.clamp_selection();
				}
			}
		}
		self.builder = None;
		self.clamp_due();
		self.save();
		self.mode = self.popup_return;
	}

	fn handle_theme(&mut self, key: KeyEvent) {
		let n = self.themes.len();
		match key.code {
			// scrolling previews live — rendering always reads the current theme
			KeyCode::Char('j') | KeyCode::Down => self.theme_idx = (self.theme_idx + 1) % n,
			KeyCode::Char('k') | KeyCode::Up => self.theme_idx = (self.theme_idx + n - 1) % n,
			KeyCode::Enter => {
				let name = self.theme().name.clone();
				self.status_msg = format!("theme: {name}");
				self.mode = Mode::Normal;
			}
			KeyCode::Esc | KeyCode::Char('q') => {
				self.theme_idx = self.theme_saved; // revert the preview
				self.status_msg = String::from("`h` for help");
				self.mode = Mode::Normal;
			}
			_ => {}
		}
	}

	fn shift_days(&mut self, n: i64) {
		self.cursor = add_days(self.cursor, n);
		self.due_selected = 0; // the due-list changed
	}

	fn shift_months(&mut self, forward: bool) {
		self.cursor = add_months(self.cursor, forward);
		self.due_selected = 0;
	}

	/// Date picker: navigate the calendar grid, type a date, or Tab between them.
	fn handle_datepicker(&mut self, key: KeyEvent) {
		match key.code {
			KeyCode::Esc => self.close_popup(),
			KeyCode::Tab => self.pick_text_focus = !self.pick_text_focus,
			KeyCode::Enter => self.commit_datepicker(),
			// when typing, keys edit the text field
			KeyCode::Backspace if self.pick_text_focus => {
				self.input.pop();
			}
			KeyCode::Char(c) if self.pick_text_focus => self.input.push(c),
			// arrows/brackets drive the calendar cursor (and focus it, so Enter picks it)
			KeyCode::Left => self.pick_to(add_days(self.pick_cursor, -1)),
			KeyCode::Right => self.pick_to(add_days(self.pick_cursor, 1)),
			KeyCode::Up => self.pick_to(add_days(self.pick_cursor, -7)),
			KeyCode::Down => self.pick_to(add_days(self.pick_cursor, 7)),
			KeyCode::Char('[') => self.pick_to(add_months(self.pick_cursor, false)),
			KeyCode::Char(']') => self.pick_to(add_months(self.pick_cursor, true)),
			_ => {}
		}
	}

	/// Move the picker cursor and focus the calendar — navigating the grid means
	/// you intend to pick that day, so Enter commits it rather than the text field.
	fn pick_to(&mut self, date: NaiveDate) {
		self.pick_cursor = date;
		self.pick_text_focus = false;
	}

	fn commit_datepicker(&mut self) {
		let Some(i) = self.target else {
			self.close_popup();
			return;
		};
		if self.pick_text_focus {
			let text = self.input.trim().to_string();
			if text.is_empty() {
				self.todo.set_due_date(i, None); // empty clears the date
			} else if let Some(d) = Item::parse_dates(&text) {
				self.todo.set_due_date(i, Some(d));
			} else {
				self.status_msg = format!("couldn't parse date: {text}");
				return; // stay open so the user can fix it
			}
		} else {
			self.todo.set_due_date(i, Some(self.pick_cursor)); // calendar pick
		}
		self.save();
		self.close_popup();
	}

	fn move_due(&mut self, delta: isize) {
		let len = self.entries_on(self.cursor).len();
		if len == 0 {
			return;
		}
		let next = (self.due_selected as isize + delta).clamp(0, len as isize - 1);
		self.due_selected = next as usize;
	}

	fn clamp_due(&mut self) {
		let len = self.entries_on(self.cursor).len();
		self.due_selected = self.due_selected.min(len.saturating_sub(1));
	}

	// ---- actions ----

	/// Run an index-based mutation on the selected item, then clamp + save.
	fn mutate(&mut self, f: impl FnOnce(&mut Todo, usize)) {
		if let Some(i) = self.selected_real() {
			f(&mut self.todo, i);
			self.clamp_selection();
			self.save();
		}
	}

	/// Open a popup, remembering the mode to return to when it closes.
	fn open_add(&mut self, due: Option<NaiveDate>) {
		self.add_due = due;
		self.input.clear();
		self.popup_return = self.mode;
		self.mode = Mode::Add;
	}

	fn open_edit(&mut self, target: usize) {
		self.target = Some(target);
		self.input = match self.mode {
			Mode::Checklist(parent) => self.todo.item_vec[parent].checklist[target]
				.description
				.clone(),
			_ => self.todo.item_vec[target].description.clone(),
		};
		self.popup_return = self.mode;
		self.mode = Mode::Edit;
	}

	fn open_due_date(&mut self, target: usize) {
		self.target = Some(target);
		self.input.clear();
		self.pick_cursor = self.todo.item_vec[target].due_date.unwrap_or(self.cursor);
		self.pick_text_focus = true; // start typing; Tab to use the calendar
		self.popup_return = self.mode;
		self.mode = Mode::DatePicker;
	}

	fn open_confirm_remove(&mut self, target: usize) {
		self.target = Some(target);
		self.popup_return = self.mode;
		self.mode = Mode::ConfirmRemove;
	}

	fn open_help(&mut self) {
		self.popup_return = self.mode; // closing returns to the originating view
		self.mode = Mode::Help;
	}

	fn close_popup(&mut self) {
		self.input.clear();
		self.add_due = None;
		self.target = None;
		self.rec_target = None;
		self.mode = self.popup_return;
		self.clamp_due();
	}

	fn commit_input(&mut self) {
		let text = self.input.trim().to_string();
		if text.is_empty() {
			self.close_popup();
			return;
		}
		match (self.mode, self.popup_return) {
			(Mode::Add, Mode::Checklist(parent)) => {
				let entries = &mut self.todo.item_vec[parent].checklist;
				entries.push(CheckItem {
					description: text,
					state: Status::Open,
				});
				self.checklist_state.select(Some(entries.len() - 1));
				self.save();
			}
			(Mode::Edit, Mode::Checklist(parent)) => {
				if let Some(i) = self.target {
					self.todo.item_vec[parent].checklist[i].description = text;
					self.save();
				}
			}
			(Mode::Add, _) => {
				self.todo.add(text);
				if let Some(d) = self.add_due {
					self.todo.set_due_date(self.todo.item_vec.len() - 1, Some(d));
				}
				self.clamp_selection();
				self.save();
			}
			(Mode::Edit, _) => match self.rec_target {
				// recurring: editing the title splits the series this-and-future
				Some((sid, date)) => {
					if let Some(new_id) = self.store.split(sid, date) {
						if let Some(s) = self.store.get_mut(new_id) {
							s.title = text;
						}
						self.save();
					}
				}
				None => {
					if let Some(i) = self.target {
						self.todo.edit(i, text);
						self.save();
					}
				}
			},
			_ => {}
		}
		self.close_popup();
	}

	fn cycle_filter(&mut self) {
		self.filter = match self.filter {
			None => Some(Status::Open),
			Some(Status::Open) => Some(Status::Ongoing),
			Some(Status::Ongoing) => Some(Status::InQuestion),
			Some(Status::InQuestion) => Some(Status::Checked),
			Some(Status::Checked) => Some(Status::Obsolete),
			Some(Status::Obsolete) => None,
		};
		self.clamp_selection();
	}

	fn quit(&mut self) {
		self.save();
		let _ = self.todo.export_to_md();
		self.should_quit = true;
	}
}

fn add_days(date: NaiveDate, n: i64) -> NaiveDate {
	let shifted = if n >= 0 {
		date.checked_add_days(Days::new(n as u64))
	} else {
		date.checked_sub_days(Days::new(n.unsigned_abs()))
	};
	shifted.unwrap_or(date)
}

fn cycle_freq(freq: Freq, forward: bool) -> Freq {
	let order = [Freq::Daily, Freq::Weekly, Freq::Monthly, Freq::Yearly];
	let i = order.iter().position(|&f| f == freq).unwrap_or(1);
	let n = order.len();
	order[if forward { (i + 1) % n } else { (i + n - 1) % n }]
}

fn add_months(date: NaiveDate, forward: bool) -> NaiveDate {
	let shifted = if forward {
		date.checked_add_months(Months::new(1))
	} else {
		date.checked_sub_months(Months::new(1))
	};
	shifted.unwrap_or(date)
}

#[cfg(test)]
mod tests {
	use super::*;

	fn key(c: char) -> KeyEvent {
		KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE)
	}

	fn press(app: &mut App, code: KeyCode) {
		app.handle_key(KeyEvent::new(code, KeyModifiers::NONE));
	}

	// Apps start in the list view for these tests; calendar tests press `c` to enter.
	fn empty_app() -> App {
		// non-existent path so save() is a no-op-ish; we only assert in-memory state
		let mut app = App::new(Todo::new("/tmp/__todo_test_unused.xit".into()));
		app.mode = Mode::Normal;
		app
	}

	fn list_app(contents: &str) -> App {
		let mut app = App::new(Todo::from_existing(contents, "/tmp/__x.xit".into()).unwrap());
		app.mode = Mode::Normal;
		app
	}

	#[test]
	fn checklist_follows_filtered_selection_and_saves_edits() {
		let list = "[x]  done\n[ ]  first\n[ ]  second\n";
		with_checklist_app(list, |app| {
			for c in "cfj".chars() {
				app.handle_key(key(c));
			}
			press(app, KeyCode::Enter);
			assert!(matches!(app.mode, Mode::Checklist(2)));
			app.handle_key(key('a'));
			press(app, KeyCode::Tab);
			assert!(matches!(app.mode, Mode::Add));
			app.handle_key(key('A'));
			press(app, KeyCode::Enter);
			app.handle_key(key('x'));
			app.handle_key(key('e'));
			app.handle_key(key('B'));
			press(app, KeyCode::Enter);
			let file = &app.todo.file_path;
			let saved = std::fs::read_to_string(file).unwrap();
			assert_eq!(saved, format!("{list}  [x]  AB\n"));
			let reopened = Todo::from_existing(&saved, file.clone()).unwrap();
			assert_eq!(reopened.item_vec[2].checked_count(), 1);
			press(app, KeyCode::Esc);
			assert!(matches!(app.mode, Mode::Normal));
			assert_eq!(app.selected_real(), Some(2));
			assert_eq!(app.filter, Some(Status::Open));
			app.handle_key(key('r'));
			assert!(app.removing_checklist());
			app.handle_key(key('n'));
			assert_eq!(app.todo.item_vec[2].checked_count(), 1);
		});
	}

	#[test]
	fn checklist_removal_preserves_the_dated_parent_and_calendar_selection() {
		let list = "[ ]  first -> 2026-06-19\n[ ]  second -> 2026-06-19\n";
		with_checklist_app(&format!("{list}  [ ]  A\n  [x]  B\n"), |app| {
			app.cursor = ymd(2026, 6, 19);
			app.handle_key(key('j'));
			app.handle_key(key('R'));
			assert!(matches!(app.mode, Mode::Calendar));
			assert!(app.builder.is_none());
			press(app, KeyCode::Enter);
			for c in "Grn".chars() {
				app.handle_key(key(c));
			}
			assert_eq!(app.todo.item_vec[1].checklist.len(), 2);
			app.handle_key(key('-'));
			app.handle_key(key('y'));
			assert_eq!(app.checklist_state.selected(), Some(0));
			app.handle_key(key('r'));
			app.handle_key(key('y'));
			assert_eq!(app.checklist_state.selected(), None);
			app.handle_key(key('a'));
			app.handle_key(key(' '));
			press(app, KeyCode::Enter);
			assert!(app.todo.item_vec[1].checklist.is_empty());
			assert_eq!(std::fs::read_to_string(&app.todo.file_path).unwrap(), list);
			press(app, KeyCode::Esc);
			assert!(matches!(app.mode, Mode::Calendar));
			assert_eq!(app.due_item(), Some(1));
			app.handle_key(key('R'));
			assert!(matches!(app.mode, Mode::Recurrence));
		});
	}

	// Isolate both the list and its recurrence sidecar for autosave tests.
	fn with_checklist_app(contents: &str, test: impl FnOnce(&mut App)) {
		let dir = std::env::temp_dir().join(format!(
			"todo-checklist-{}-{:?}",
			std::process::id(),
			std::thread::current().id()
		));
		std::fs::create_dir(&dir).unwrap();
		let file = dir.join("tasks.xit").to_string_lossy().into_owned();
		test(&mut App::new(Todo::from_existing(contents, file).unwrap()));
		std::fs::remove_dir_all(dir).unwrap();
	}

	#[test]
	fn calendar_is_the_default_view() {
		let app = App::new(Todo::new("/tmp/__x.xit".into()));
		assert!(matches!(app.mode, Mode::Calendar));
	}

	#[test]
	fn list_shows_only_undated_todos() {
		let app = list_app("[ ]  dated -> 2026-06-19\n[ ]  undated\n");
		assert_eq!(app.visible_indices(), vec![1]); // only the undated one
	}

	#[test]
	fn add_popup_commits_item() {
		let mut app = empty_app();
		press(&mut app, KeyCode::Char('a')); // open Add
		for c in "buy milk".chars() {
			app.handle_key(key(c));
		}
		press(&mut app, KeyCode::Enter); // commit
		assert_eq!(app.todo.item_vec.len(), 1);
		assert_eq!(app.todo.item_vec[0].description, "buy milk");
		assert!(matches!(app.mode, Mode::Normal));
	}

	#[test]
	fn esc_cancels_add() {
		let mut app = empty_app();
		press(&mut app, KeyCode::Char('a'));
		app.handle_key(key('x'));
		press(&mut app, KeyCode::Esc);
		assert!(app.todo.item_vec.is_empty());
	}

	#[test]
	fn status_keys_and_filter_mapping() {
		let mut app = list_app("[ ]  a\n[ ]  b\n");
		// select second item, mark ongoing
		press(&mut app, KeyCode::Char('j'));
		app.handle_key(key('@'));
		assert_eq!(app.todo.item_vec[1].state, Status::Ongoing);
		// filter to Ongoing -> only item b visible, selection maps to real index 1
		app.handle_key(key('f')); // None -> Open
		assert_eq!(app.filter, Some(Status::Open));
		assert_eq!(app.visible_indices(), vec![0]);
		app.handle_key(key('f')); // Open -> Ongoing
		assert_eq!(app.visible_indices(), vec![1]);
	}

	#[test]
	fn due_date_popup_sets_date() {
		let mut app = list_app("[ ]  a\n");
		press(&mut app, KeyCode::Char('D'));
		for c in "2026-07-01".chars() {
			app.handle_key(key(c));
		}
		press(&mut app, KeyCode::Enter);
		assert_eq!(
			app.todo.item_vec[0].due_date,
			chrono::NaiveDate::from_ymd_opt(2026, 7, 1)
		);
	}

	fn ymd(y: i32, m: u32, d: u32) -> NaiveDate {
		NaiveDate::from_ymd_opt(y, m, d).unwrap()
	}

	#[test]
	fn calendar_cursor_navigation() {
		let mut app = empty_app();
		app.cursor = ymd(2026, 6, 19);
		press(&mut app, KeyCode::Char('c'));
		assert!(matches!(app.mode, Mode::Calendar));
		press(&mut app, KeyCode::Right); // +1 day
		assert_eq!(app.cursor, ymd(2026, 6, 20));
		press(&mut app, KeyCode::Down); // +1 week
		assert_eq!(app.cursor, ymd(2026, 6, 27));
		press(&mut app, KeyCode::Up); // -1 week
		assert_eq!(app.cursor, ymd(2026, 6, 20));
		press(&mut app, KeyCode::Char(']')); // next month (day clamps)
		assert_eq!(app.cursor, ymd(2026, 7, 20));
		press(&mut app, KeyCode::Char('[')); // prev month
		assert_eq!(app.cursor, ymd(2026, 6, 20));
		press(&mut app, KeyCode::Esc); // back to list
		assert!(matches!(app.mode, Mode::Normal));
	}

	#[test]
	fn items_due_on_filters_by_date() {
		let mut app = empty_app();
		app.todo.add("has date".into());
		app.todo.set_due_date(0, Some(ymd(2026, 6, 19)));
		app.todo.add("no date".into());
		assert_eq!(app.items_due_on(ymd(2026, 6, 19)), vec![0]);
		assert!(app.items_due_on(ymd(2026, 6, 20)).is_empty());
	}

	#[test]
	fn calendar_add_stamps_cursor_date() {
		let mut app = empty_app();
		app.cursor = ymd(2026, 6, 19);
		press(&mut app, KeyCode::Char('c')); // enter calendar
		press(&mut app, KeyCode::Char('a')); // add, due on cursor
		for c in "dentist".chars() {
			app.handle_key(key(c));
		}
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.todo.item_vec[0].description, "dentist");
		assert_eq!(app.todo.item_vec[0].due_date, Some(ymd(2026, 6, 19)));
		assert!(matches!(app.mode, Mode::Calendar)); // back in the calendar
	}

	#[test]
	fn calendar_edit_targets_selected_due_item() {
		let mut app = empty_app();
		app.cursor = ymd(2026, 6, 19);
		app.todo.add("a".into());
		app.todo.set_due_date(0, Some(ymd(2026, 6, 19)));
		app.todo.add("b".into());
		app.todo.set_due_date(1, Some(ymd(2026, 6, 19)));
		press(&mut app, KeyCode::Char('c'));
		press(&mut app, KeyCode::Char('j')); // select 2nd due item
		assert_eq!(app.due_selected, 1);
		press(&mut app, KeyCode::Char('e'));
		assert_eq!(app.input, "b"); // prefilled
		press(&mut app, KeyCode::Backspace);
		for c in "bravo".chars() {
			app.handle_key(key(c));
		}
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.todo.item_vec[1].description, "bravo");
		assert_eq!(app.todo.item_vec[0].description, "a"); // sibling untouched
		assert!(matches!(app.mode, Mode::Calendar));
	}

	#[test]
	fn help_opens_with_h_from_list_and_calendar() {
		let mut app = empty_app();
		// from the list
		app.handle_key(key('h'));
		assert!(matches!(app.mode, Mode::Help));
		app.handle_key(key('x')); // any key closes
		assert!(matches!(app.mode, Mode::Normal));
		// from the calendar — and it returns to the calendar, not the list
		press(&mut app, KeyCode::Char('c'));
		app.handle_key(key('h'));
		assert!(matches!(app.mode, Mode::Help));
		app.handle_key(key('x'));
		assert!(matches!(app.mode, Mode::Calendar));
	}

	fn two_due_calendar() -> App {
		let mut app = empty_app();
		app.cursor = ymd(2026, 6, 19);
		app.todo.add("a".into());
		app.todo.set_due_date(0, Some(ymd(2026, 6, 19)));
		app.todo.add("b".into());
		app.todo.set_due_date(1, Some(ymd(2026, 6, 19)));
		press(&mut app, KeyCode::Char('c'));
		app
	}

	#[test]
	fn calendar_status_and_priority_edits() {
		let mut app = two_due_calendar();
		app.handle_key(key('@')); // first -> ongoing
		assert_eq!(app.todo.item_vec[0].state, Status::Ongoing);
		app.handle_key(key('>')); // first priority +1
		assert_eq!(app.todo.item_vec[0].priority, 1);
		press(&mut app, KeyCode::Char('j')); // select 2nd
		app.handle_key(key('x')); // toggle done
		assert_eq!(app.todo.item_vec[1].state, Status::Checked);
		assert!(matches!(app.mode, Mode::Calendar)); // never left the calendar
	}

	#[test]
	fn calendar_remove_confirms_and_returns() {
		let mut app = two_due_calendar();
		press(&mut app, KeyCode::Char('r'));
		assert!(matches!(app.mode, Mode::ConfirmRemove));
		app.handle_key(key('y'));
		assert_eq!(app.todo.item_vec.len(), 1);
		assert_eq!(app.todo.item_vec[0].description, "b"); // removed "a"
		assert!(matches!(app.mode, Mode::Calendar)); // back to calendar, not Normal
	}

	#[test]
	fn calendar_due_date_change_moves_item_off_cursor() {
		let mut app = two_due_calendar();
		press(&mut app, KeyCode::Char('D'));
		for c in "2026-07-01".chars() {
			app.handle_key(key(c));
		}
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.todo.item_vec[0].due_date, Some(ymd(2026, 7, 1)));
		assert_eq!(app.items_due_on(app.cursor).len(), 1); // only "b" remains on cursor
		assert_eq!(app.due_selected, 0); // clamped
		assert!(matches!(app.mode, Mode::Calendar));
	}

	#[test]
	fn datepicker_calendar_pick_sets_date() {
		let mut app = list_app("[ ]  task\n");
		app.cursor = ymd(2026, 6, 19);
		// open picker on the selected item
		press(&mut app, KeyCode::Char('D'));
		assert!(matches!(app.mode, Mode::DatePicker));
		assert_eq!(app.pick_cursor, ymd(2026, 6, 19)); // started at the view cursor
		press(&mut app, KeyCode::Tab); // switch to calendar focus
		assert!(!app.pick_text_focus);
		press(&mut app, KeyCode::Right); // +1 day on the grid
		press(&mut app, KeyCode::Down); // +1 week
		press(&mut app, KeyCode::Enter); // commit the cursor date
		assert_eq!(app.todo.item_vec[0].due_date, Some(ymd(2026, 6, 27)));
		assert!(matches!(app.mode, Mode::Normal));
	}

	#[test]
	fn datepicker_scroll_then_enter_saves_without_tab() {
		// reproduces the reported bug: open picker, scroll the grid, Enter -> saves
		let mut app = list_app("[ ]  task\n");
		app.cursor = ymd(2026, 6, 19);
		press(&mut app, KeyCode::Char('D'));
		assert!(app.pick_text_focus); // starts in text mode
		press(&mut app, KeyCode::Right); // scrolling the grid switches focus to it
		assert!(!app.pick_text_focus);
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.todo.item_vec[0].due_date, Some(ymd(2026, 6, 20))); // saved, not cleared
	}

	#[test]
	fn datepicker_text_sets_date_from_list() {
		let mut app = list_app("[ ]  task\n"); // undated, shown in the list
		press(&mut app, KeyCode::Char('D'));
		for c in "2026-07-01".chars() {
			app.handle_key(key(c)); // text focus is the default
		}
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.todo.item_vec[0].due_date, Some(ymd(2026, 7, 1)));
	}

	#[test]
	fn datepicker_clears_date_from_calendar() {
		// a dated todo lives in the calendar; clear it by submitting an empty picker
		let mut app = empty_app();
		app.cursor = ymd(2026, 7, 1);
		app.todo.add("task".into());
		app.todo.set_due_date(0, Some(ymd(2026, 7, 1)));
		press(&mut app, KeyCode::Char('c')); // calendar; item is due on the cursor
		press(&mut app, KeyCode::Char('D')); // picker on the due item, empty text
		press(&mut app, KeyCode::Enter); // empty -> clear
		assert_eq!(app.todo.item_vec[0].due_date, None);
	}

	#[test]
	fn theme_picker_previews_then_reverts_or_keeps() {
		let mut app = empty_app();
		assert!(app.themes.len() >= 2, "need >1 theme to test");
		let start = app.theme_idx;
		// open picker, preview the next theme, cancel -> reverts
		press(&mut app, KeyCode::Char('t'));
		assert!(matches!(app.mode, Mode::Theme));
		press(&mut app, KeyCode::Down);
		assert_eq!(app.theme_idx, start + 1); // live preview applied
		press(&mut app, KeyCode::Esc);
		assert_eq!(app.theme_idx, start); // reverted
		assert!(matches!(app.mode, Mode::Normal));
		// open again, preview, keep with Enter
		press(&mut app, KeyCode::Char('t'));
		press(&mut app, KeyCode::Down);
		press(&mut app, KeyCode::Enter);
		assert_eq!(app.theme_idx, start + 1);
		assert!(matches!(app.mode, Mode::Normal));
	}

	fn recurring_app() -> (App, u64) {
		use crate::recur::rule::Recurrence;
		let mut app = App::new(Todo::new("/tmp/__rec.xit".into())); // Calendar mode by default
		let rule = Recurrence::from_rrule("FREQ=WEEKLY;BYDAY=MO").unwrap();
		let id = app.store.add("Water".into(), 0, rule, ymd(2026, 6, 1));
		app.cursor = ymd(2026, 6, 8); // a Monday occurrence
		app.due_selected = 0;
		(app, id)
	}

	#[test]
	fn complete_recurring_occurrence_toggles_done_override() {
		let (mut app, id) = recurring_app();
		app.handle_key(key('x')); // complete -> frozen Done override
		assert!(matches!(
			app.store.get(id).unwrap().overrides.get(&ymd(2026, 6, 8)),
			Some(Override::Done(_))
		));
		app.handle_key(key('x')); // toggle off -> cleared
		assert!(app.store.get(id).unwrap().overrides.is_empty());
	}

	#[test]
	fn recurring_status_and_skip() {
		let (mut app, id) = recurring_app();
		app.handle_key(key('@')); // ongoing -> State override
		assert!(matches!(
			app.store.get(id).unwrap().overrides.get(&ymd(2026, 6, 8)),
			Some(Override::State(Status::Ongoing))
		));
		app.handle_key(key('o')); // undo -> cleared
		assert!(app.store.get(id).unwrap().overrides.is_empty());
		app.handle_key(key('r')); // remove -> opens the recurring submenu
		assert!(matches!(app.mode, Mode::RecurRemove));
		app.handle_key(key('s')); // skip this occurrence
		assert!(app.store.get(id).unwrap().exdates.contains(&ymd(2026, 6, 8)));
		assert!(!app.store.get(id).unwrap().occurs_on(ymd(2026, 6, 8)));
		assert!(matches!(app.mode, Mode::Calendar));
	}

	#[test]
	fn builder_creates_series_at_cursor() {
		let mut app = App::new(Todo::new("/tmp/__rec.xit".into())); // Calendar mode
		app.cursor = ymd(2026, 6, 1); // a Monday
		app.handle_key(key('R')); // open builder (create)
		assert!(matches!(app.mode, Mode::Recurrence));
		// type a title (field 0 is focused), then commit with defaults (weekly on cursor weekday)
		for c in "Standup".chars() {
			app.handle_key(key(c));
		}
		app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
		assert!(matches!(app.mode, Mode::Calendar));
		assert_eq!(app.store.series.len(), 1);
		let s = &app.store.series[0];
		assert_eq!(s.title, "Standup");
		assert!(s.occurs_on(ymd(2026, 6, 1)));
		assert!(s.occurs_on(ymd(2026, 6, 8))); // weekly
	}

	#[test]
	fn editing_recurring_title_splits_this_and_future() {
		let (mut app, id) = recurring_app(); // weekly Mon, anchor 6/1, cursor 6/8
		app.handle_key(key('e')); // edit title of the 6/8 occurrence
		assert!(matches!(app.mode, Mode::Edit));
		// replace the prefilled title
		for _ in 0.."Water".len() {
			app.handle_key(KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE));
		}
		for c in "Hydrate".chars() {
			app.handle_key(key(c));
		}
		app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE));
		// original series capped before 6/8; a new series carries the new title from 6/8
		let old = app.store.get(id).unwrap();
		assert_eq!(old.view(ymd(2026, 6, 1)).0, "Water"); // earlier occurrence unchanged
		assert!(!old.occurs_on(ymd(2026, 6, 8))); // capped
		let future = app.store.series.iter().find(|s| s.id != id).unwrap();
		assert_eq!(future.view(ymd(2026, 6, 8)).0, "Hydrate");
		assert!(future.occurs_on(ymd(2026, 6, 15))); // phase preserved
	}

	#[test]
	fn pressing_R_on_a_dated_item_prefills_and_converts_it() {
		let mut app = App::new(
			Todo::from_existing("[ ]  ! gym -> 2026-06-19\n", "/tmp/__rec.xit".into()).unwrap(),
		);
		app.cursor = ymd(2026, 6, 19); // the item's due date
		app.due_selected = 0; // the dated item is the selected entry
		app.handle_key(key('R'));
		assert!(matches!(app.mode, Mode::Recurrence));
		let b = app.builder.as_ref().unwrap();
		assert_eq!(b.title, "gym"); // prefilled from the item
		assert_eq!(b.priority, 1);
		assert_eq!(b.from_item, Some(0));
		app.handle_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)); // commit (weekly default)
		assert_eq!(app.store.series.len(), 1);
		assert_eq!(app.store.series[0].title, "gym");
		assert_eq!(app.store.series[0].priority, 1);
		assert!(app.todo.item_vec.is_empty()); // the one-off item was converted away
	}

	#[test]
	fn builder_arrows_navigate_fields() {
		let mut app = App::new(Todo::new("/tmp/__rec.xit".into()));
		app.handle_key(key('R')); // open builder, field 0
		assert_eq!(app.builder.as_ref().unwrap().field, 0);
		press(&mut app, KeyCode::Down);
		assert_eq!(app.builder.as_ref().unwrap().field, 1);
		press(&mut app, KeyCode::Down);
		assert_eq!(app.builder.as_ref().unwrap().field, 2);
		press(&mut app, KeyCode::Up);
		assert_eq!(app.builder.as_ref().unwrap().field, 1);
		// Left/Right still change the focused value (freq), not the field
		let before = app.builder.as_ref().unwrap().freq;
		press(&mut app, KeyCode::Right);
		assert_ne!(format!("{:?}", app.builder.as_ref().unwrap().freq), format!("{before:?}"));
		assert_eq!(app.builder.as_ref().unwrap().field, 1); // field unchanged
	}

	#[test]
	fn add_popup_tab_converts_to_recurring() {
		let mut app = App::new(Todo::new("/tmp/__rec.xit".into())); // Calendar mode
		app.cursor = ymd(2026, 6, 1);
		press(&mut app, KeyCode::Char('a')); // add, due on cursor
		assert!(matches!(app.mode, Mode::Add));
		for c in "Standup".chars() {
			app.handle_key(key(c));
		}
		press(&mut app, KeyCode::Tab); // hand off to the recurrence builder
		assert!(matches!(app.mode, Mode::Recurrence));
		assert_eq!(app.builder.as_ref().unwrap().title, "Standup");
		press(&mut app, KeyCode::Enter);
		assert!(app.todo.item_vec.is_empty()); // nothing added as a one-off
		assert_eq!(app.store.series.len(), 1);
		assert_eq!(app.store.series[0].title, "Standup");
		assert_eq!(app.store.series[0].anchor, ymd(2026, 6, 1));
	}
}
