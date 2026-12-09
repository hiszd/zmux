use std::{
  borrow::Cow,
  collections::HashMap,
  path::PathBuf,
};

use thiserror::Error;

/// The user-visible name that identifies a Session.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SessionName(String);

impl SessionName {
  /// Creates a Session name from any string-like value.
  pub fn new(value: impl Into<String>) -> Self { Self(value.into()) }

  /// Returns the Session name as a string slice.
  pub fn get(&self) -> &str { &self.0 }
}

/// Stable identifier for a Workspace within the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct WorkspaceId(u64);

impl WorkspaceId {
  /// Wraps a numeric Workspace identifier.
  pub const fn new(value: u64) -> Self { Self(value) }

  /// Returns the underlying numeric identifier.
  pub const fn get(self) -> u64 { self.0 }
}

/// Stable identifier for a Tab within the application.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TabId(u64);

impl TabId {
  /// Wraps a numeric Tab identifier.
  pub const fn new(value: u64) -> Self { Self(value) }

  /// Returns the underlying numeric identifier.
  pub const fn get(self) -> u64 { self.0 }
}

/// Failure to maintain Session membership invariants.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SessionError {
  /// A Session or added Workspace must contain at least one Tab.
  #[error("a Session requires a Workspace containing at least one Tab")]
  EmptyWorkspace,
  /// The Session already contains a Workspace with the supplied identifier.
  #[error("Workspace ID already exists in this Session")]
  DuplicateWorkspace,
}

/// Describes the effect of closing a Tab through its Session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionTabCloseOutcome {
  /// No Workspace contained the requested Tab.
  NotFound,
  /// The Tab closed while its Workspace remained open.
  TabClosed,
  /// Closing the Tab also removed its now-empty Workspace.
  WorkspaceClosed,
  /// Closing the Tab also removed the final Workspace and Session.
  SessionClosed,
}

/// Describes the effect of closing a Tab within a Workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TabCloseOutcome {
  /// The Workspace did not contain the requested Tab.
  NotFound,
  /// The removed Tab was the Workspace's final Tab.
  WorkspaceEmpty,
  /// The active Tab was closed; the payload is the newly active Tab.
  ActiveTabChanged(TabId),
  /// An inactive Tab was closed; the payload remains active.
  ActiveTabUnchanged(TabId),
}

/// A Tab whose stored index changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TabIndexChange {
  /// Tab whose index changed.
  pub tab_id: TabId,
  /// Index before the move.
  pub previous_index: usize,
  /// Index after the move.
  pub index: usize,
}

/// Reasons a Tab cannot move to a requested index.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum TabMoveError {
  /// The Tab is not in any Workspace of the Session.
  #[error("Tab does not exist in the Session")]
  TabNotFound,
  /// Tab indices start at 1.
  #[error("tab index must be at least 1, not {0}")]
  NotPositive(i64),
  /// The index is above the largest index in use.
  #[error("tab index {index} is outside 1..={max}")]
  OutOfRange { index: i64, max: usize },
}

/// Outcome of moving focus back to the previously focused item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LastOutcome<Id> {
  /// The previous item is now focused.
  Switched(Id),
  /// No other item has been focused since the current one became active.
  NoPrevious,
  /// The previous item no longer exists, so focus is unchanged.
  PreviousRemoved,
}

/// A grouping of Tabs with a working directory and active Tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Workspace {
  id: WorkspaceId,
  working_directory: PathBuf,
  explicit_name: Option<String>,
  /// Tab identifiers in ascending index order.
  tabs: Vec<TabId>,
  /// Stored one-based index of each Tab; unique within the Workspace.
  indices: HashMap<TabId, usize>,
  active_tab: Option<TabId>,
  /// Tab focused before the current one; may refer to a removed Tab.
  previous_tab: Option<TabId>,
}

/// A collection of Workspaces with one active Workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Session {
  name: SessionName,
  workspaces: Vec<Workspace>,
  active_workspace: Option<WorkspaceId>,
  /// Workspace focused before the current one; may refer to a removed Workspace.
  previous_workspace: Option<WorkspaceId>,
}

impl Session {
  /// Creates a Session whose initial Workspace becomes active.
  ///
  /// # Errors
  ///
  /// Returns [`SessionError::EmptyWorkspace`] if the initial Workspace has no Tabs.
  pub fn try_new(name: SessionName, initial_workspace: Workspace) -> Result<Self, SessionError> {
    if initial_workspace.tabs.is_empty() {
      return Err(SessionError::EmptyWorkspace);
    }
    let active_workspace = initial_workspace.id;
    Ok(Self {
      name,
      workspaces: vec![initial_workspace],
      active_workspace: Some(active_workspace),
      previous_workspace: None,
    })
  }

  /// Returns this Session's name.
  pub fn name(&self) -> &SessionName { &self.name }

  /// Replaces this Session's name.
  pub fn set_name(&mut self, name: SessionName) { self.name = name; }

  /// Returns all Workspaces in insertion order.
  pub fn workspaces(&self) -> &[Workspace] { &self.workspaces }

  /// Returns the active Workspace identifier, if the Session has one.
  pub const fn active_workspace_id(&self) -> Option<WorkspaceId> { self.active_workspace }

  /// Returns the active Workspace, if the Session has one.
  pub fn active_workspace(&self) -> Option<&Workspace> {
    let active_workspace = self.active_workspace?;
    self
      .workspaces
      .iter()
      .find(|workspace| workspace.id == active_workspace)
  }

  /// Returns mutable access to the active Workspace, if the Session has one.
  pub fn active_workspace_mut(&mut self) -> Option<&mut Workspace> {
    let active_workspace = self.active_workspace?;
    self
      .workspaces
      .iter_mut()
      .find(|workspace| workspace.id == active_workspace)
  }

  /// Returns mutable access to a Workspace with the given identifier.
  pub fn workspace_mut(&mut self, workspace_id: WorkspaceId) -> Option<&mut Workspace> {
    self
      .workspaces
      .iter_mut()
      .find(|workspace| workspace.id == workspace_id)
  }

  /// Returns the active Tab in the active Workspace, if one exists.
  pub fn active_tab(&self) -> Option<TabId> { self.active_workspace()?.active_tab() }

  /// Adds a Workspace and makes it active.
  ///
  /// # Errors
  ///
  /// Returns [`SessionError::EmptyWorkspace`] if the Workspace has no Tabs, or
  /// [`SessionError::DuplicateWorkspace`] if its identifier is already present.
  pub fn add_workspace(&mut self, workspace: Workspace) -> Result<(), SessionError> {
    self.add_workspace_with_focus(workspace, true)
  }

  /// Adds a Workspace, making it active only when `focus` is set (or when
  /// there is no active Workspace yet, so the Session always has one).
  ///
  /// # Errors
  ///
  /// Returns [`SessionError::EmptyWorkspace`] if the Workspace has no Tabs, or
  /// [`SessionError::DuplicateWorkspace`] if its identifier is already present.
  pub fn add_workspace_with_focus(
    &mut self,
    workspace: Workspace,
    focus: bool,
  ) -> Result<(), SessionError> {
    if workspace.tabs.is_empty() {
      return Err(SessionError::EmptyWorkspace);
    }
    if self
      .workspaces
      .iter()
      .any(|existing| existing.id == workspace.id)
    {
      return Err(SessionError::DuplicateWorkspace);
    }
    if focus || self.active_workspace.is_none() {
      self.set_active_workspace(workspace.id);
    }
    self.workspaces.push(workspace);
    Ok(())
  }

  /// Makes the identified Workspace active.
  ///
  /// Returns `true` only when the active Workspace changes.
  pub fn select_workspace(&mut self, workspace_id: WorkspaceId) -> bool {
    if !self
      .workspaces
      .iter()
      .any(|workspace| workspace.id == workspace_id)
      || self.active_workspace == Some(workspace_id)
    {
      return false;
    }
    self.set_active_workspace(workspace_id);
    true
  }

  /// Returns the previously focused Workspace, if it is still in this Session.
  pub fn previous_workspace_id(&self) -> Option<WorkspaceId> {
    self.previous_workspace.filter(|workspace_id| {
      self
        .workspaces
        .iter()
        .any(|workspace| workspace.id == *workspace_id)
    })
  }

  /// Makes the previously focused Workspace active.
  ///
  /// Swaps the current and previous Workspace, so repeated calls toggle between them.
  pub fn last_workspace(&mut self) -> LastOutcome<WorkspaceId> {
    let Some(previous) = self.previous_workspace else {
      return LastOutcome::NoPrevious;
    };
    if !self
      .workspaces
      .iter()
      .any(|workspace| workspace.id == previous)
    {
      return LastOutcome::PreviousRemoved;
    }
    self.set_active_workspace(previous);
    LastOutcome::Switched(previous)
  }

  /// Changes the active Workspace and records the old one as previous.
  fn set_active_workspace(&mut self, next: WorkspaceId) {
    let previous = self.active_workspace.replace(next);
    if let Some(previous) = previous
      && previous != next
    {
      self.previous_workspace = Some(previous);
    }
  }

  /// Selects a Tab in the active Workspace.
  ///
  /// Returns `true` only when the active Tab changes.
  pub fn select_tab(&mut self, tab_id: TabId) -> bool {
    let Some(active_workspace) = self.active_workspace else {
      return false;
    };
    self
      .workspaces
      .iter_mut()
      .find(|workspace| workspace.id == active_workspace)
      .is_some_and(|workspace| workspace.select_tab(tab_id))
  }

  /// Adds a Tab to the active Workspace and selects it.
  ///
  /// Returns `false` if there is no active Workspace or the identifier is already in use.
  pub fn add_tab_to_active_workspace(&mut self, tab_id: TabId) -> bool {
    if self
      .workspaces
      .iter()
      .any(|workspace| workspace.tabs.contains(&tab_id))
    {
      return false;
    }
    let Some(active_workspace) = self.active_workspace else {
      return false;
    };
    self
      .workspaces
      .iter_mut()
      .find(|workspace| workspace.id == active_workspace)
      .is_some_and(|workspace| workspace.add_tab(tab_id))
  }

  /// Moves a Tab to another index within the Workspace that contains it.
  ///
  /// # Errors
  ///
  /// Returns [`TabMoveError`] if no Workspace contains the Tab or the index is invalid.
  pub fn move_tab(
    &mut self,
    tab_id: TabId,
    index: i64,
  ) -> Result<Vec<TabIndexChange>, TabMoveError> {
    self
      .workspaces
      .iter_mut()
      .find(|workspace| workspace.tabs.contains(&tab_id))
      .ok_or(TabMoveError::TabNotFound)?
      .move_tab(tab_id, index)
  }

  /// Closes a Tab and removes its Workspace or Session if that becomes empty.
  pub fn close_tab(&mut self, tab_id: TabId) -> SessionTabCloseOutcome {
    let Some(workspace_index) = self
      .workspaces
      .iter()
      .position(|workspace| workspace.tabs.contains(&tab_id))
    else {
      return SessionTabCloseOutcome::NotFound;
    };
    let workspace_id = self.workspaces[workspace_index].id;
    let outcome = self.workspaces[workspace_index].close_tab(tab_id);
    if outcome == TabCloseOutcome::NotFound {
      return SessionTabCloseOutcome::NotFound;
    }
    if outcome != TabCloseOutcome::WorkspaceEmpty {
      return SessionTabCloseOutcome::TabClosed;
    }

    self.workspaces.remove(workspace_index);
    if self.workspaces.is_empty() {
      self.active_workspace = None;
      return SessionTabCloseOutcome::SessionClosed;
    }
    if self.active_workspace == Some(workspace_id) {
      let next_index = workspace_index.min(self.workspaces.len() - 1);
      self.set_active_workspace(self.workspaces[next_index].id);
    }
    SessionTabCloseOutcome::WorkspaceClosed
  }

  /// Removes a Workspace and reports whether that also closes the Session.
  pub fn close_workspace(&mut self, workspace_id: WorkspaceId) -> SessionTabCloseOutcome {
    let Some(workspace_index) = self
      .workspaces
      .iter()
      .position(|workspace| workspace.id == workspace_id)
    else {
      return SessionTabCloseOutcome::NotFound;
    };
    self.workspaces.remove(workspace_index);
    if self.workspaces.is_empty() {
      self.active_workspace = None;
      return SessionTabCloseOutcome::SessionClosed;
    }
    if self.active_workspace == Some(workspace_id) {
      let next_index = workspace_index.min(self.workspaces.len() - 1);
      self.set_active_workspace(self.workspaces[next_index].id);
    }
    SessionTabCloseOutcome::WorkspaceClosed
  }
}

impl Workspace {
  /// Creates an empty Workspace.
  ///
  /// An empty or absent explicit name is derived from the working directory.
  pub fn new(id: WorkspaceId, working_directory: PathBuf, explicit_name: Option<String>) -> Self {
    Self {
      id,
      working_directory,
      explicit_name: explicit_name.filter(|name| !name.is_empty()),
      tabs: Vec::new(),
      indices: HashMap::new(),
      active_tab: None,
      previous_tab: None,
    }
  }

  /// Returns this Workspace's identifier.
  pub const fn id(&self) -> WorkspaceId { self.id }

  /// Returns the directory used when creating Tabs in this Workspace.
  pub fn working_directory(&self) -> &std::path::Path { &self.working_directory }

  /// Returns the explicitly assigned name, if any.
  pub fn explicit_name(&self) -> Option<&str> { self.explicit_name.as_deref() }

  /// Changes the directory used when creating future Tabs.
  pub fn set_working_directory(&mut self, working_directory: PathBuf) {
    self.working_directory = working_directory;
  }

  /// Sets an explicit name, or restores the directory-derived name for `None` or an empty string.
  pub fn set_name(&mut self, name: Option<String>) {
    self.explicit_name = name.filter(|name| !name.is_empty());
  }

  /// Adds and selects a Tab at the smallest unused positive index unless its identifier is already present.
  pub fn add_tab(&mut self, tab_id: TabId) -> bool { self.add_tab_with_focus(tab_id, true) }

  /// Adds a Tab at the smallest unused positive index unless its identifier
  /// is already present, selecting it only when `focus` is set (or when
  /// there is no active Tab yet, so the Workspace always has one). A
  /// background Tab leaves the active and previous Tabs untouched.
  pub fn add_tab_with_focus(&mut self, tab_id: TabId, focus: bool) -> bool {
    if self.indices.contains_key(&tab_id) {
      return false;
    }
    let mut index = 1;
    while self.indices.values().any(|held| *held == index) {
      index += 1;
    }
    self.indices.insert(tab_id, index);
    self.tabs.push(tab_id);
    self.sort_tabs();
    if focus || self.active_tab.is_none() {
      self.set_active_tab(tab_id);
    }
    true
  }

  /// Returns the stored one-based index of a Tab in this Workspace.
  pub fn index_of(&self, tab_id: TabId) -> Option<usize> { self.indices.get(&tab_id).copied() }

  /// Returns the Tab stored at a one-based index, if one exists.
  pub fn tab_at_index(&self, index: usize) -> Option<TabId> {
    self
      .indices
      .iter()
      .find_map(|(tab_id, held)| (*held == index).then_some(*tab_id))
  }

  /// Moves a Tab to a one-based index.
  ///
  /// An index held by another Tab swaps the two indices. Returns the changes made,
  /// which is empty when the Tab already has `index`.
  ///
  /// # Errors
  ///
  /// Returns [`TabMoveError`] if the Tab is absent, the index is below one, or the
  /// index is above the largest index in use.
  pub fn move_tab(
    &mut self,
    tab_id: TabId,
    index: i64,
  ) -> Result<Vec<TabIndexChange>, TabMoveError> {
    let current = self
      .indices
      .get(&tab_id)
      .copied()
      .ok_or(TabMoveError::TabNotFound)?;
    let target = usize::try_from(index)
      .ok()
      .filter(|target| *target >= 1)
      .ok_or(TabMoveError::NotPositive(index))?;
    let max = self.indices.values().copied().max().unwrap_or(current);
    if target > max {
      return Err(TabMoveError::OutOfRange { index, max });
    }
    if target == current {
      return Ok(Vec::new());
    }

    let occupant = self
      .indices
      .iter()
      .find_map(|(candidate, held)| (*held == target).then_some(*candidate));
    let mut changes = vec![TabIndexChange {
      tab_id,
      previous_index: current,
      index: target,
    }];
    self.indices.insert(tab_id, target);
    if let Some(occupant) = occupant {
      self.indices.insert(occupant, current);
      changes.push(TabIndexChange {
        tab_id: occupant,
        previous_index: target,
        index: current,
      });
    }
    self.sort_tabs();
    Ok(changes)
  }

  /// Keeps `tabs` in ascending index order.
  fn sort_tabs(&mut self) {
    let indices = &self.indices;
    self.tabs.sort_by_key(|tab_id| indices[tab_id]);
  }

  /// Returns the Tab whose index is nearest to `index`; ties choose the lower index.
  fn nearest_tab(&self, index: usize) -> Option<TabId> {
    self.tabs.iter().copied().min_by_key(|tab_id| {
      let candidate = self.indices[tab_id];
      (candidate.abs_diff(index), candidate)
    })
  }

  /// Returns the active Tab identifier, if one exists.
  pub const fn active_tab(&self) -> Option<TabId> { self.active_tab }

  /// Selects a Tab in this Workspace.
  ///
  /// Returns `true` only when the active Tab changes.
  pub fn select_tab(&mut self, tab_id: TabId) -> bool {
    if !self.tabs.contains(&tab_id) || self.active_tab == Some(tab_id) {
      return false;
    }
    self.set_active_tab(tab_id);
    true
  }

  /// Returns the previously focused Tab, if it is still in this Workspace.
  pub fn previous_tab(&self) -> Option<TabId> {
    self
      .previous_tab
      .filter(|tab_id| self.tabs.contains(tab_id))
  }

  /// Makes the previously focused Tab active.
  ///
  /// Swaps the current and previous Tab, so repeated calls toggle between them.
  pub fn last_tab(&mut self) -> LastOutcome<TabId> {
    let Some(previous) = self.previous_tab else {
      return LastOutcome::NoPrevious;
    };
    if !self.tabs.contains(&previous) {
      return LastOutcome::PreviousRemoved;
    }
    self.set_active_tab(previous);
    LastOutcome::Switched(previous)
  }

  /// Changes the active Tab and records the old one as previous.
  fn set_active_tab(&mut self, next: TabId) {
    let previous = self.active_tab.replace(next);
    if let Some(previous) = previous
      && previous != next
    {
      self.previous_tab = Some(previous);
    }
  }

  /// Removes a Tab and, when it was selected, selects the Tab with the nearest index.
  ///
  /// Remaining Tabs keep their indices.
  pub fn close_tab(&mut self, tab_id: TabId) -> TabCloseOutcome {
    let Some(closed_index) = self.indices.remove(&tab_id) else {
      return TabCloseOutcome::NotFound;
    };
    let was_active = self.active_tab == Some(tab_id);
    self.tabs.retain(|candidate| *candidate != tab_id);
    if self.tabs.is_empty() {
      self.active_tab = None;
      return TabCloseOutcome::WorkspaceEmpty;
    }
    if !was_active && let Some(active_tab) = self.active_tab {
      return TabCloseOutcome::ActiveTabUnchanged(active_tab);
    }

    let Some(next_active) = self.nearest_tab(closed_index) else {
      self.active_tab = None;
      return TabCloseOutcome::WorkspaceEmpty;
    };
    self.set_active_tab(next_active);
    TabCloseOutcome::ActiveTabChanged(next_active)
  }

  /// Returns Tab identifiers in Workspace order.
  pub fn tabs(&self) -> &[TabId] { &self.tabs }

  /// Returns the explicit name or the working-directory basename.
  pub fn name(&self) -> Cow<'_, str> {
    if let Some(name) = &self.explicit_name {
      return Cow::Borrowed(name);
    }

    self
      .working_directory
      .file_name()
      .unwrap_or_else(|| self.working_directory.as_os_str())
      .to_string_lossy()
  }
}

#[cfg(test)]
mod tests {
  use std::path::PathBuf;

  use super::{
    LastOutcome,
    Session,
    SessionName,
    SessionTabCloseOutcome,
    TabCloseOutcome,
    TabId,
    TabIndexChange,
    TabMoveError,
    Workspace,
    WorkspaceId,
  };

  fn workspace(id: u64, tab_ids: &[u64]) -> Workspace {
    let mut workspace =
      Workspace::new(WorkspaceId::new(id), PathBuf::from(format!("/work/{id}")), None);
    for tab_id in tab_ids {
      assert!(workspace.add_tab(TabId::new(*tab_id)));
    }
    workspace
  }

  // Developer approved: do not remove.
  #[test]
  fn workspace_name_defaults_to_directory_basename_and_tracks_directory_edits() {
    let mut workspace = Workspace::new(WorkspaceId::new(1), PathBuf::from("/work/alpha"), None);

    assert_eq!(workspace.name(), "alpha");

    workspace.set_working_directory(PathBuf::from("/work/beta"));

    assert_eq!(workspace.name(), "beta");
  }

  // Developer approved: do not remove.
  #[test]
  fn explicit_workspace_name_survives_directory_edits_and_can_be_cleared() {
    let mut workspace = Workspace::new(
      WorkspaceId::new(2),
      PathBuf::from("/work/alpha"),
      Some("frontend".to_owned()),
    );
    workspace.set_working_directory(PathBuf::from("/work/beta"));

    assert_eq!(workspace.name(), "frontend");

    workspace.set_name(None);

    assert_eq!(workspace.name(), "beta");
  }

  // Developer approved: do not remove.
  #[test]
  fn empty_explicit_workspace_name_uses_directory_basename() {
    let workspace =
      Workspace::new(WorkspaceId::new(7), PathBuf::from("/work/alpha"), Some(String::new()));

    assert_eq!(workspace.name(), "alpha");
  }

  // Developer approved: do not remove.
  #[test]
  fn newly_added_tab_becomes_the_workspace_active_tab() {
    let mut workspace = Workspace::new(WorkspaceId::new(3), PathBuf::from("/work"), None);
    let first = TabId::new(10);
    let second = TabId::new(11);

    assert!(workspace.add_tab(first));
    assert_eq!(workspace.active_tab(), Some(first));

    assert!(workspace.add_tab(second));
    assert_eq!(workspace.active_tab(), Some(second));
  }

  // Developer approved: do not remove.
  #[test]
  fn background_tab_preserves_active_and_previous_tab() {
    let mut workspace = Workspace::new(WorkspaceId::new(3), PathBuf::from("/work"), None);
    let first = TabId::new(10);
    let second = TabId::new(11);
    let background = TabId::new(12);

    assert!(workspace.add_tab(first));
    assert!(workspace.add_tab(second));
    assert!(workspace.add_tab_with_focus(background, false));
    assert_eq!(workspace.active_tab(), Some(second));
    assert_eq!(workspace.previous_tab(), Some(first));
    assert_eq!(workspace.index_of(background), Some(3));
  }

  // Developer approved: do not remove.
  #[test]
  fn background_tab_in_empty_workspace_becomes_active() {
    let mut workspace = Workspace::new(WorkspaceId::new(3), PathBuf::from("/work"), None);
    let only = TabId::new(10);

    assert!(workspace.add_tab_with_focus(only, false));
    assert_eq!(workspace.active_tab(), Some(only));
  }

  // Developer approved: do not remove.
  #[test]
  fn closing_active_tab_selects_the_lower_index_on_a_tie() {
    let mut workspace = Workspace::new(WorkspaceId::new(4), PathBuf::from("/work"), None);
    let tabs = [TabId::new(20), TabId::new(21), TabId::new(22)];
    for tab in tabs {
      assert!(workspace.add_tab(tab));
    }
    assert!(workspace.select_tab(tabs[1]));

    assert_eq!(workspace.close_tab(tabs[1]), TabCloseOutcome::ActiveTabChanged(tabs[0]));
    assert_eq!(workspace.active_tab(), Some(tabs[0]));
  }

  #[test]
  fn closing_active_tab_selects_the_nearest_index_when_not_tied() {
    let mut workspace = workspace(13, &[100, 101, 102, 103]);

    assert_eq!(
      workspace.close_tab(TabId::new(103)),
      TabCloseOutcome::ActiveTabChanged(TabId::new(102))
    );
    assert_eq!(workspace.active_tab(), Some(TabId::new(102)));
  }

  #[test]
  fn tab_indices_fill_the_smallest_gap_and_survive_removals() {
    let mut workspace = Workspace::new(WorkspaceId::new(8), PathBuf::from("/work"), None);
    let [first, second, third] = [TabId::new(50), TabId::new(51), TabId::new(52)];
    for tab in [first, second, third] {
      assert!(workspace.add_tab(tab));
    }
    assert_eq!(workspace.close_tab(second), TabCloseOutcome::ActiveTabUnchanged(third));

    assert_eq!(workspace.index_of(first), Some(1));
    assert_eq!(workspace.index_of(third), Some(3));
    let fourth = TabId::new(53);
    assert!(workspace.add_tab(fourth));
    assert_eq!(workspace.index_of(fourth), Some(2));
    assert_eq!(workspace.tabs(), &[first, fourth, third]);
  }

  #[test]
  fn moving_to_an_occupied_index_swaps_the_two_tabs() {
    let mut workspace = workspace(9, &[60, 61, 62]);

    assert_eq!(
      workspace.move_tab(TabId::new(62), 1),
      Ok(vec![
        TabIndexChange {
          tab_id: TabId::new(62),
          previous_index: 3,
          index: 1,
        },
        TabIndexChange {
          tab_id: TabId::new(60),
          previous_index: 1,
          index: 3,
        },
      ])
    );
    assert_eq!(workspace.tabs(), &[TabId::new(62), TabId::new(61), TabId::new(60)]);
  }

  #[test]
  fn moving_to_an_unused_index_within_range_assigns_it() {
    let mut workspace = workspace(10, &[70, 71, 72]);
    assert_eq!(
      workspace.close_tab(TabId::new(71)),
      TabCloseOutcome::ActiveTabUnchanged(TabId::new(72))
    );

    assert_eq!(
      workspace.move_tab(TabId::new(70), 2),
      Ok(vec![TabIndexChange {
        tab_id: TabId::new(70),
        previous_index: 1,
        index: 2,
      }])
    );
    assert_eq!(workspace.tabs(), &[TabId::new(70), TabId::new(72)]);
  }

  #[test]
  fn moving_rejects_indices_below_one_or_above_the_largest_index() {
    let mut workspace = workspace(11, &[80, 81]);

    assert_eq!(workspace.move_tab(TabId::new(80), 0), Err(TabMoveError::NotPositive(0)));
    assert_eq!(workspace.move_tab(TabId::new(80), -1), Err(TabMoveError::NotPositive(-1)));
    assert_eq!(
      workspace.move_tab(TabId::new(80), 3),
      Err(TabMoveError::OutOfRange { index: 3, max: 2 })
    );
    assert_eq!(workspace.move_tab(TabId::new(99), 1), Err(TabMoveError::TabNotFound));
  }

  #[test]
  fn moving_to_the_current_index_changes_nothing() {
    let mut workspace = workspace(12, &[90, 91]);

    assert_eq!(workspace.move_tab(TabId::new(91), 2), Ok(Vec::new()));
  }

  // Developer approved: do not remove.
  #[test]
  fn closing_final_tab_marks_workspace_for_cascading_removal() {
    let mut workspace = Workspace::new(WorkspaceId::new(5), PathBuf::from("/work"), None);
    let only_tab = TabId::new(30);
    assert!(workspace.add_tab(only_tab));

    assert_eq!(workspace.close_tab(only_tab), TabCloseOutcome::WorkspaceEmpty);
    assert!(workspace.tabs().is_empty());
    assert_eq!(workspace.active_tab(), None);
  }

  // Developer approved: do not remove.
  #[test]
  fn closing_inactive_tab_preserves_workspace_selection() {
    let mut workspace = Workspace::new(WorkspaceId::new(6), PathBuf::from("/work"), None);
    let first = TabId::new(40);
    let second = TabId::new(41);
    assert!(workspace.add_tab(first));
    assert!(workspace.add_tab(second));

    assert_eq!(workspace.close_tab(first), TabCloseOutcome::ActiveTabUnchanged(second));
    assert_eq!(workspace.active_tab(), Some(second));
  }

  // Developer approved: do not remove.
  #[test]
  fn switching_workspaces_restores_each_workspace_last_active_tab() {
    let first_workspace = workspace(1, &[1, 2]);
    let first_workspace_id = first_workspace.id();
    let second_workspace = workspace(2, &[3]);
    let second_workspace_id = second_workspace.id();
    let mut session = Session::try_new(SessionName::new("7"), first_workspace)
      .expect("a workspace with tabs can start a session");

    assert!(session.add_workspace(second_workspace).is_ok());
    assert_eq!(session.active_workspace_id(), Some(second_workspace_id));

    assert!(session.select_workspace(first_workspace_id));
    assert_eq!(session.active_tab(), Some(TabId::new(2)));
    assert!(session.add_tab_to_active_workspace(TabId::new(4)));
    assert_eq!(session.active_tab(), Some(TabId::new(4)));
    assert!(session.select_tab(TabId::new(1)));

    assert!(session.select_workspace(second_workspace_id));
    assert_eq!(session.active_tab(), Some(TabId::new(3)));

    assert!(session.select_workspace(first_workspace_id));
    assert_eq!(session.active_tab(), Some(TabId::new(1)));
  }

  // Developer approved: do not remove.
  #[test]
  fn background_workspace_preserves_active_workspace() {
    let first_workspace = workspace(1, &[1]);
    let first_workspace_id = first_workspace.id();
    let second_workspace = workspace(2, &[2]);
    let mut session = Session::try_new(SessionName::new("7"), first_workspace)
      .expect("a workspace with tabs can start a session");

    assert!(
      session
        .add_workspace_with_focus(second_workspace, false)
        .is_ok()
    );
    assert_eq!(session.active_workspace_id(), Some(first_workspace_id));
    assert_eq!(session.previous_workspace_id(), None);
  }

  // Developer approved: do not remove.
  #[test]
  fn closing_tabs_cascades_through_workspace_and_session() {
    let first_workspace = workspace(1, &[1, 2]);
    let first_workspace_id = first_workspace.id();
    let second_workspace = workspace(2, &[3]);
    let mut session = Session::try_new(SessionName::new("8"), first_workspace)
      .expect("a workspace with tabs can start a session");
    session
      .add_workspace(second_workspace)
      .expect("new workspace contains a tab");

    assert_eq!(session.close_tab(TabId::new(3)), SessionTabCloseOutcome::WorkspaceClosed);
    assert_eq!(session.active_workspace_id(), Some(first_workspace_id));
    assert_eq!(session.active_tab(), Some(TabId::new(2)));

    assert_eq!(session.close_tab(TabId::new(1)), SessionTabCloseOutcome::TabClosed);
    assert_eq!(session.close_tab(TabId::new(2)), SessionTabCloseOutcome::SessionClosed);
    assert_eq!(session.active_workspace_id(), None);
  }

  #[test]
  fn last_tab_toggles_between_the_two_most_recently_focused_tabs() {
    let mut workspace = workspace(1, &[1, 2]);

    assert_eq!(workspace.last_tab(), LastOutcome::Switched(TabId::new(1)));
    assert_eq!(workspace.active_tab(), Some(TabId::new(1)));
    assert_eq!(workspace.last_tab(), LastOutcome::Switched(TabId::new(2)));
    assert_eq!(workspace.active_tab(), Some(TabId::new(2)));
  }

  #[test]
  fn last_tab_without_history_changes_nothing() {
    let mut workspace = workspace(1, &[1]);

    assert_eq!(workspace.last_tab(), LastOutcome::NoPrevious);
    assert_eq!(workspace.active_tab(), Some(TabId::new(1)));
  }

  #[test]
  fn last_tab_reports_removed_previous_and_keeps_focus() {
    let mut workspace = workspace(1, &[1, 2]);
    workspace.close_tab(TabId::new(1));

    assert_eq!(workspace.last_tab(), LastOutcome::PreviousRemoved);
    assert_eq!(workspace.active_tab(), Some(TabId::new(2)));
  }

  #[test]
  fn closing_the_active_tab_makes_the_removed_tab_the_previous_one() {
    let mut workspace = workspace(1, &[1, 2, 3]);
    assert!(workspace.select_tab(TabId::new(2)));
    workspace.close_tab(TabId::new(2));

    assert_eq!(workspace.last_tab(), LastOutcome::PreviousRemoved);
    assert_eq!(workspace.active_tab(), Some(TabId::new(1)));
  }

  #[test]
  fn selecting_the_already_active_tab_keeps_previous_history() {
    let mut workspace = workspace(1, &[1, 2]);

    assert!(!workspace.select_tab(TabId::new(2)));
    assert_eq!(workspace.last_tab(), LastOutcome::Switched(TabId::new(1)));
  }

  #[test]
  fn last_workspace_toggles_and_reports_removed_or_missing_history() {
    let mut session = Session::try_new(SessionName::new("9"), workspace(1, &[1]))
      .expect("a workspace with tabs can start a session");
    assert_eq!(session.last_workspace(), LastOutcome::NoPrevious);

    session
      .add_workspace(workspace(2, &[2]))
      .expect("new workspace contains a tab");
    assert_eq!(session.last_workspace(), LastOutcome::Switched(WorkspaceId::new(1)));
    assert_eq!(session.active_workspace_id(), Some(WorkspaceId::new(1)));
    assert_eq!(session.last_workspace(), LastOutcome::Switched(WorkspaceId::new(2)));

    assert_eq!(
      session.close_workspace(WorkspaceId::new(1)),
      SessionTabCloseOutcome::WorkspaceClosed
    );
    assert_eq!(session.last_workspace(), LastOutcome::PreviousRemoved);
    assert_eq!(session.active_workspace_id(), Some(WorkspaceId::new(2)));
  }
}
