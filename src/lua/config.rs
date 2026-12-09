use std::{
  cell::{
    Cell,
    RefCell,
  },
  collections::{
    HashMap,
    VecDeque,
  },
  path::{
    Path,
    PathBuf,
  },
  rc::Rc,
  sync::mpsc::{
    Receiver,
    Sender,
  },
  time::Duration,
};

use mlua::{
  Function,
  Lua,
  Result as LuaResult,
  Table,
  UserData,
  Value,
  Variadic,
};
use ratatui::style::{
  Color,
  Modifier,
  Style,
};
use zmux::protocol::{
  HeadlessRequest,
  HeadlessResult,
  HeadlessSession,
  HeadlessTab,
  HeadlessWorkspace,
  SessionSnapshot,
};

use crate::{
  clipboard::{
    ClipboardMode,
    GetClipboardMode,
  },
  input::{
    KeyMap,
    key_notation::{
      KeyStroke,
      normalize_prefix_key,
      parse_key_notation,
    },
  },
  transport::Endpoint,
  ui::{
    BarPosition,
    ColorDefinition,
    ColorSource,
    CursorShape,
    DrawerBorder,
    DrawerSide,
    HorizontalAlignment,
    LayoutAxis,
    StyleAttribute,
    StyleDefinition,
    StyleDefinitionPatch,
    StyleRegistry,
    StyleSource,
    ToastPosition,
    UiChild,
    UiElementOptions,
    UiElementProperty,
    UiElementType,
    UiElementValue,
    UiHit,
    UiKeyLegendEntry,
    UiLifecycleState,
    UiSize,
    UiSlice,
    UiTree,
  },
};

pub const CONFIG_API_VERSION: u32 = 1;
pub const DEFAULT_CONFIG_SOURCE: &str = include_str!("../../defaults/zmux.lua");
const DEFAULT_LUA_API_SOURCE: &str = include_str!("../../lua/defaults.lua");
const MAX_UI_LIFECYCLE_CALLBACKS: usize = 1024;
const EMBEDDED_LUA_MODULES: &[(&str, &str)] = &[
  ("fun", include_str!("../../lua/vendor/fun.lua")),
  ("switch", include_str!("../../lua/vendor/switch.lua")),
  ("zmux.ui.pick", include_str!("../../lua/ui/pick.lua")),
  ("zmux.ui.text", include_str!("../../lua/ui/text.lua")),
  ("zmux.ui.notifications", include_str!("../../lua/ui/notifications.lua")),
  ("zmux.ui.workspace", include_str!("../../lua/ui/workspace.lua")),
  ("zmux.ui.session", include_str!("../../lua/ui/session.lua")),
  ("zmux.ui.tab", include_str!("../../lua/ui/tab.lua")),
  ("zmux.ui.input", include_str!("../../lua/ui/input.lua")),
  ("zmux.util", include_str!("../../lua/util.lua")),
];

pub struct AppConfig {
  pub config_api_version: Option<u32>,
  pub live_reload: bool,
  pub keymap: KeyMap,
  pub cursor_shape: CursorShape,
  pub set_clipboard: ClipboardMode,
  pub get_clipboard: GetClipboardMode,
  pub default_shell: Option<PathBuf>,
  pub prefix_key: KeyStroke,
  pub sequence_timeout: Duration,
  pub lua: LuaConfig,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LaunchState {
  pub command: String,
  pub session_name: Option<String>,
  pub create_if_missing: bool,
  pub fail_if_exists: bool,
  pub require_session: bool,
  pub picker_query: Option<String>,
  pub working_directory: PathBuf,
}

impl Default for AppConfig {
  fn default() -> Self {
    load_config(DEFAULT_CONFIG_SOURCE).expect("built-in Lua defaults are valid")
  }
}

#[derive(Clone, Debug)]
pub struct TabSnapshot {
  pub id: u64,
  pub name: String,
  pub index: usize,
  pub process: Option<String>,
  pub directory: Option<PathBuf>,
  pub selected: bool,
  pub previous: bool,
  pub exit_code: Option<u32>,
  pub program_status: Option<zmux::protocol::ProgramStatus>,
}

#[derive(Clone, Debug, Default)]
pub struct AppSnapshot {
  pub session: Option<SessionSnapshot>,
  pub last_error: Option<String>,
  pub tabs: Vec<TabSnapshot>,
  pub active_tab: Option<usize>,
  pub leader_mode: bool,
  pub terminal_rows: u16,
  pub terminal_columns: u16,
}

#[derive(Clone, Debug, Default)]
pub struct AppEvent {
  pub name: String,
  pub session_number: Option<String>,
  pub session_id: Option<u64>,
  pub workspace_id: Option<u64>,
  pub workspace_index: Option<usize>,
  pub previous_workspace_id: Option<u64>,
  pub workspace_name: Option<String>,
  pub workspace_directory: Option<PathBuf>,
  pub tab_id: Option<u64>,
  pub index: Option<usize>,
  pub previous_index: Option<usize>,
  pub process: Option<String>,
  pub directory: Option<PathBuf>,
  pub tab_name: Option<String>,
  pub exit_code: Option<u32>,
  pub rows: Option<u16>,
  pub columns: Option<u16>,
  pub active: Option<bool>,
  pub program_status: Option<zmux::protocol::ProgramStatus>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeCommand {
  Redraw,
  Detach,
  KillSession {
    id: Option<u64>,
  },
  SwitchSession(String),
  CreateSession {
    name: Option<String>,
    working_directory: PathBuf,
    workspace_name: Option<String>,
    callback: Option<u64>,
  },
  StopServer,
  CreateWorkspace {
    session_id: Option<u64>,
    working_directory: PathBuf,
    name: Option<String>,
    focus: bool,
    callback: Option<u64>,
  },
  UpdateWorkspace {
    id: Option<u64>,
    working_directory: PathBuf,
    name: Option<String>,
  },
  SelectWorkspace(u64),
  LastWorkspace,
  CloseWorkspace {
    id: Option<u64>,
  },
  LastSession,
  NewTab {
    workspace_id: Option<u64>,
    name: Option<String>,
    command: Option<Vec<String>>,
    focus: bool,
    callback: Option<u64>,
  },
  LastTab,
  CloseTab {
    id: Option<u64>,
  },
  SelectTab(usize),
  SelectTabById(u64),
  SwitchSessionById(u64),
  RenameTab {
    id: u64,
    name: Option<String>,
  },
  MoveTab {
    id: u64,
    index: i64,
  },
  RenameSession {
    id: Option<u64>,
    name: String,
  },
  SendTab {
    id: u64,
    text: String,
  },
  SendTabKey {
    id: u64,
    keys: Vec<String>,
  },
  ReloadConfig,
  PreAttachServer {
    request: HeadlessRequest,
    callback: Option<u64>,
  },
}

#[derive(Clone, Copy, Debug)]
pub enum WhichKeyHeight {
  Percent(u16),
  Rows(u16),
}

impl WhichKeyHeight {
  pub fn rows(self, screen_height: u16) -> u16 {
    let maximum = (u32::from(screen_height) * 60 / 100) as u16;
    match self {
      Self::Percent(percent) => {
        ((u32::from(screen_height) * u32::from(percent)) / 100).min(u32::from(maximum)) as u16
      }
      Self::Rows(rows) => rows.min(maximum),
    }
  }
}

#[derive(Clone, Copy, Debug)]
pub struct WhichKeyOptions {
  pub max_columns: usize,
  pub max_height: WhichKeyHeight,
}

impl Default for WhichKeyOptions {
  fn default() -> Self {
    Self {
      max_columns: 7,
      max_height: WhichKeyHeight::Percent(55),
    }
  }
}

#[derive(Clone, Debug)]
pub struct PtyOptions {
  pub border: DrawerBorder,
  pub border_style: StyleSource,
}

#[derive(Clone, Debug)]
pub struct UiOptions {
  pub top_bars: u16,
  pub bottom_bars: u16,
  pub which: WhichKeyOptions,
  pub pty: PtyOptions,
}

pub struct StringPickerCompletion {
  completed: Rc<Cell<bool>>,
  selected: Rc<RefCell<Option<String>>>,
}

impl StringPickerCompletion {
  pub fn is_complete(&self) -> bool { self.completed.get() }

  pub fn selected(&self) -> Option<String> { self.selected.borrow().clone() }
}

pub struct LuaCallback {
  function: Function,
  pub await_completion: bool,
}

/// Who registered an event subscription, which decides when it is removed.
#[derive(Clone)]
enum SubscriptionOwner {
  /// Registered with `cmd.event.on`; kept for the loaded configuration.
  Config,
  /// Registered by a UI node; removed when the node is destroyed.
  UiNode { id: u64, functions: UiNodeFunctions },
}

/// The Lua functions a UI node exposes to its event callbacks.
///
/// They capture the tree rather than the node's handle, so a subscription does
/// not keep the handle, and therefore the node, alive.
#[derive(Clone)]
pub(crate) struct UiNodeFunctions {
  set: Function,
  destroy: Function,
}

/// Narrows a subscription to one Session, Workspace, or Tab.
#[derive(Clone, Default)]
struct EventScope {
  session: Option<u64>,
  workspace: Option<u64>,
  tab: Option<u64>,
}

impl EventScope {
  /// Returns the index bucket for this scope's most specific component.
  fn index_key(&self) -> ScopeKey {
    if let Some(tab) = self.tab {
      ScopeKey::Tab(tab)
    } else if let Some(workspace) = self.workspace {
      ScopeKey::Workspace(workspace)
    } else if let Some(session) = self.session {
      ScopeKey::Session(session)
    } else {
      ScopeKey::Global
    }
  }

  /// Returns whether every component of this scope names the event's object.
  fn matches(&self, event: &AppEvent) -> bool {
    self
      .session
      .is_none_or(|session| event.session_id == Some(session))
      && self
        .workspace
        .is_none_or(|workspace| event.workspace_id == Some(workspace))
      && self.tab.is_none_or(|tab| event.tab_id == Some(tab))
  }
}

#[derive(Clone, PartialEq, Eq, Hash)]
enum ScopeKey {
  Global,
  Session(u64),
  Workspace(u64),
  Tab(u64),
}

#[derive(Clone)]
struct EventSubscription {
  id: u64,
  scope: EventScope,
  owner: SubscriptionOwner,
  await_completion: bool,
  function: Function,
}

/// Event subscriptions indexed by event name and most specific scope.
///
/// Dispatch looks up only the buckets that can contain a match for the event,
/// so callbacks scoped to other objects are never called.
#[derive(Default)]
struct EventSubscriptions {
  next_id: u64,
  by_name_and_scope: HashMap<(&'static str, ScopeKey), Vec<EventSubscription>>,
}

impl EventSubscriptions {
  fn allocate_id(&mut self) -> u64 {
    self.next_id += 1;
    self.next_id
  }

  fn insert(&mut self, name: &'static str, subscription: EventSubscription) {
    let key = subscription.scope.index_key();
    self
      .by_name_and_scope
      .entry((name, key))
      .or_default()
      .push(subscription);
  }

  fn retain(&mut self, mut keep: impl FnMut(&EventSubscription) -> bool) {
    for subscriptions in self.by_name_and_scope.values_mut() {
      subscriptions.retain(&mut keep);
    }
    self
      .by_name_and_scope
      .retain(|_, subscriptions| !subscriptions.is_empty());
  }

  fn remove(&mut self, id: u64) { self.retain(|subscription| subscription.id != id); }

  /// Returns every subscription for `name`, whatever its scope.
  fn named(&self, name: &str) -> Vec<EventSubscription> {
    let mut found: Vec<_> = self
      .by_name_and_scope
      .iter()
      .filter(|((candidate, _), _)| *candidate == name)
      .flat_map(|(_, subscriptions)| subscriptions.iter().cloned())
      .collect();
    found.sort_by_key(|subscription| subscription.id);
    found
  }

  /// Returns the subscriptions whose scope contains `event`, in registration order.
  fn matching(&self, event: &AppEvent) -> Vec<EventSubscription> {
    let Some(name) = canonical_event_name(&event.name) else {
      return Vec::new();
    };
    let mut keys = vec![ScopeKey::Global];
    if let Some(session) = event.session_id {
      keys.push(ScopeKey::Session(session));
    }
    if let Some(workspace) = event.workspace_id {
      keys.push(ScopeKey::Workspace(workspace));
    }
    if let Some(tab) = event.tab_id {
      keys.push(ScopeKey::Tab(tab));
    }
    let mut found = Vec::new();
    for key in keys {
      if let Some(subscriptions) = self.by_name_and_scope.get(&(name, key)) {
        found.extend(
          subscriptions
            .iter()
            .filter(|subscription| subscription.scope.matches(event))
            .cloned(),
        );
      }
    }
    found.sort_by_key(|subscription| subscription.id);
    found
  }
}

#[derive(Clone, Copy)]
enum UiHandleKind {
  Node,
  Element,
}

#[derive(Clone, Copy)]
struct UiHandleRelease {
  kind: UiHandleKind,
  id: u64,
}

struct UiHandleLease {
  release: UiHandleRelease,
  sender: Sender<UiHandleRelease>,
}

impl UserData for UiHandleLease {
}

#[derive(Clone)]
struct StyleGroupReference(String);

impl UserData for StyleGroupReference {
}

impl Drop for UiHandleLease {
  fn drop(&mut self) { let _ = self.sender.send(self.release); }
}

#[derive(Clone, Copy)]
enum UiLifecycleEventKind {
  Focus,
  Blur,
  Show,
  Hide,
}

impl UiLifecycleEventKind {
  fn callback_field(self) -> &'static str {
    match self {
      Self::Focus => "__zmux_ui_on_focus",
      Self::Blur => "__zmux_ui_on_blur",
      Self::Show => "__zmux_ui_on_show",
      Self::Hide => "__zmux_ui_on_hide",
    }
  }
}

#[derive(Clone, Copy)]
struct UiLifecycleEvent {
  element_id: u64,
  kind: UiLifecycleEventKind,
}

fn capture_ui_lifecycle_state(tree: &RefCell<UiTree>) -> UiLifecycleState {
  tree.borrow().lifecycle_state()
}

fn record_ui_lifecycle_changes(
  pending: &RefCell<VecDeque<UiLifecycleEvent>>,
  before: UiLifecycleState,
  after: UiLifecycleState,
) {
  let previous_focus = before.focused_element;
  let focused = after.focused_element;
  if previous_focus != focused
    && let Some(previous_focus) = previous_focus
  {
    pending.borrow_mut().push_back(UiLifecycleEvent {
      element_id: previous_focus,
      kind: UiLifecycleEventKind::Blur,
    });
  }

  let previous_visibility: HashMap<_, _> = before.visibility.into_iter().collect();
  for (element_id, visible) in after.visibility {
    if previous_visibility
      .get(&element_id)
      .copied()
      .unwrap_or(false)
      != visible
    {
      pending.borrow_mut().push_back(UiLifecycleEvent {
        element_id,
        kind: if visible {
          UiLifecycleEventKind::Show
        } else {
          UiLifecycleEventKind::Hide
        },
      });
    }
  }

  if previous_focus != focused
    && let Some(element_id) = focused
  {
    pending.borrow_mut().push_back(UiLifecycleEvent {
      element_id,
      kind: UiLifecycleEventKind::Focus,
    });
  }
}

#[derive(Clone)]
struct UiApiContext {
  tree: Rc<RefCell<UiTree>>,
  handles: Table,
  leases: Table,
  release_sender: Sender<UiHandleRelease>,
  snapshot: Rc<RefCell<AppSnapshot>>,
  subscriptions: Rc<RefCell<EventSubscriptions>>,
  pending_ui_lifecycle: Rc<RefCell<VecDeque<UiLifecycleEvent>>>,
  commands: Rc<RefCell<VecDeque<RuntimeCommand>>>,
  warnings: Rc<RefCell<Vec<String>>>,
  config_loading: Rc<Cell<bool>>,
  in_callback: Rc<Cell<bool>>,
}

/// Lua callbacks waiting for the stable id of a created item. Runtime commands carry
/// only the token, which keeps the Lua function inside the config runtime.
#[derive(Default)]
struct CreatedCallbacks {
  next_token: Cell<u64>,
  pending: RefCell<HashMap<u64, Function>>,
}

impl CreatedCallbacks {
  /// Stores a callback and returns the token that identifies it.
  fn register(&self, callback: Function) -> u64 {
    let token = self.next_token.get().wrapping_add(1);
    self.next_token.set(token);
    self.pending.borrow_mut().insert(token, callback);
    token
  }

  fn register_optional(&self, callback: Option<Function>) -> Option<u64> {
    callback.map(|callback| self.register(callback))
  }

  fn take(&self, token: u64) -> Option<Function> { self.pending.borrow_mut().remove(&token) }
}

/// Mouse event passed to an element or node `on_mouse` callback.
///
/// `row` and `column` are 0-based and relative to the receiving node or element.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UiMouseEvent {
  /// One of `press`, `release`, `drag`, `move`, or `scroll`.
  pub kind: &'static str,
  /// `left`, `middle`, or `right` for button events.
  pub button: Option<&'static str>,
  /// `up`, `down`, `left`, or `right` for scroll events.
  pub direction: Option<&'static str>,
  pub shift: bool,
  pub alt: bool,
  pub ctrl: bool,
  pub row: u16,
  pub column: u16,
}

pub struct LuaConfig {
  lua: Lua,
  options: Table,
  globals: Table,
  snapshot: Rc<RefCell<AppSnapshot>>,
  subscriptions: Rc<RefCell<EventSubscriptions>>,
  commands: Rc<RefCell<VecDeque<RuntimeCommand>>>,
  warnings: Rc<RefCell<Vec<String>>>,
  in_event_callback: Rc<Cell<bool>>,
  reload_requested: Cell<bool>,
  ui_tree: Rc<RefCell<UiTree>>,
  pending_ui_lifecycle: Rc<RefCell<VecDeque<UiLifecycleEvent>>>,
  styles: Rc<RefCell<StyleRegistry>>,
  ui_handles: Table,
  created_callbacks: Rc<CreatedCallbacks>,
  _ui_leases: Table,
  ui_releases: RefCell<Receiver<UiHandleRelease>>,
  launch: Table,
  session_summaries: Rc<RefCell<Vec<HeadlessSession>>>,
  server_endpoint: Rc<RefCell<Option<Endpoint>>>,
}

impl LuaConfig {
  pub fn sync_state(&self, snapshot: &AppSnapshot) -> LuaResult<()> {
    *self.snapshot.borrow_mut() = snapshot.clone();
    // `Table::clear` in mlua 0.11.6 leaves a stack value behind on LuaJIT.
    let keys = self
      .globals
      .clone()
      .pairs::<Value, Value>()
      .map(|entry| entry.map(|(key, _)| key))
      .collect::<LuaResult<Vec<_>>>()?;
    for key in keys {
      self.globals.set(key, Value::Nil)?;
    }
    let tabs = self
      .lua
      .create_table_with_capacity(snapshot.tabs.len(), 0)?;
    let mut tab_values = Vec::with_capacity(snapshot.tabs.len());
    for tab in &snapshot.tabs {
      let value = self.lua.create_table()?;
      value.set("id", tab.id.to_string())?;
      value.set("name", (!tab.name.is_empty()).then_some(tab.name.as_str()))?;
      value.set("index", tab.index)?;
      value.set("process", tab.process.as_deref())?;
      value.set("directory", tab_directory(tab.directory.as_deref()))?;
      value.set("selected", tab.selected)?;
      value.set("previous", tab.previous)?;
      value.set("exit_code", tab.exit_code)?;
      value.set("program_status", match &tab.program_status {
        Some(status) => Value::Table(program_status_to_lua(&self.lua, status)?),
        None => Value::Nil,
      })?;
      value.set("running", tab.exit_code.is_none())?;
      tabs.set(tab.index, value.clone())?;
      tab_values.push(value);
    }
    let active_tab = snapshot
      .active_tab
      .and_then(|active| tab_values.get(active).cloned());
    let terminal = self.lua.create_table()?;
    terminal.set("rows", snapshot.terminal_rows)?;
    terminal.set("columns", snapshot.terminal_columns)?;
    self.globals.set("tabs", tabs)?;
    self.globals.set("active_tab", active_tab)?;
    let session_value = if let Some(session) = &snapshot.session {
      let workspaces = self
        .lua
        .create_table_with_capacity(session.workspaces.len(), 0)?;
      let mut workspace_values = Vec::with_capacity(session.workspaces.len());
      for (index, workspace) in session.workspaces.iter().enumerate() {
        let value = self.lua.create_table()?;
        value.set("id", workspace.id.to_string())?;
        value.set("index", index + 1)?;
        value.set("name", workspace.name.as_str())?;
        value.set("explicit_name", workspace.explicit_name.as_deref())?;
        value.set("working_directory", workspace.working_directory.to_string_lossy().as_ref())?;
        value.set("selected", workspace.id == session.active_workspace_id)?;
        value.set("previous", Some(workspace.id) == session.previous_workspace_id)?;
        let workspace_tabs = self
          .lua
          .create_table_with_capacity(workspace.tabs.len(), 0)?;
        let mut tab_values = Vec::with_capacity(workspace.tabs.len());
        for tab in workspace.tabs.iter() {
          let tab_value = self.lua.create_table()?;
          tab_value.set("id", tab.id.to_string())?;
          tab_value.set("name", (!tab.name.is_empty()).then_some(tab.name.as_str()))?;
          tab_value.set("index", tab.index)?;
          tab_value.set("process", tab.process.as_deref())?;
          tab_value.set("directory", tab_directory(tab.directory.as_deref()))?;
          tab_value.set("selected", tab.id == workspace.active_tab_id)?;
          tab_value.set("previous", Some(tab.id) == workspace.previous_tab_id)?;
          tab_value.set("exit_code", tab.exit_code)?;
          tab_value.set("program_status", match &tab.program_status {
            Some(status) => Value::Table(program_status_to_lua(&self.lua, status)?),
            None => Value::Nil,
          })?;
          tab_value.set("running", tab.exit_code.is_none())?;
          workspace_tabs.set(tab.index, tab_value.clone())?;
          tab_values.push(tab_value);
        }
        let active_workspace_tab = workspace
          .tabs
          .iter()
          .position(|tab| tab.id == workspace.active_tab_id)
          .and_then(|active| tab_values.get(active).cloned());
        value.set("tabs", workspace_tabs)?;
        value.set("active_tab", active_workspace_tab)?;
        workspaces.set(index + 1, value.clone())?;
        workspace_values.push(value);
      }
      let active_workspace = session
        .workspaces
        .iter()
        .position(|workspace| workspace.id == session.active_workspace_id)
        .and_then(|active| workspace_values.get(active).cloned());
      let session_value = self.lua.create_table()?;
      session_value.set("id", session.id.to_string())?;
      session_value.set("number", session.number.clone())?;
      session_value.set("name", session.number.clone())?;
      session_value.set("active_workspace_id", session.active_workspace_id.to_string())?;
      session_value.set("workspaces", workspaces.clone())?;
      session_value.set("active_workspace", active_workspace.clone())?;
      self.globals.set("workspaces", workspaces)?;
      self.globals.set("active_workspace", active_workspace)?;
      mlua::Value::Table(session_value)
    } else {
      self.globals.set("workspaces", self.lua.create_table()?)?;
      self.globals.set("active_workspace", mlua::Value::Nil)?;
      mlua::Value::Nil
    };
    self.globals.set("mode", "tui")?;
    self.globals.set("machine", crate::platform::host_name())?;
    self.globals.set("session", session_value)?;
    self
      .globals
      .set("last_error", snapshot.last_error.as_deref())?;
    self.globals.set("leader_mode", snapshot.leader_mode)?;
    self.globals.set("terminal", terminal)?;
    Ok(())
  }

  /// Returns the `cmd.event.on` subscriptions for `name`, whatever their scope.
  pub fn event_handlers(&self, name: &str) -> Vec<LuaCallback> {
    let name = canonical_event_name(name).unwrap_or(name);
    self
      .subscriptions
      .borrow()
      .named(name)
      .into_iter()
      .filter(|subscription| matches!(subscription.owner, SubscriptionOwner::Config))
      .map(lua_callback)
      .collect()
  }

  /// Returns the `cmd.event.on` subscriptions that should receive `event`.
  pub fn matching_event_handlers(&self, event: &AppEvent) -> Vec<LuaCallback> {
    self
      .subscriptions
      .borrow()
      .matching(event)
      .into_iter()
      .filter(|subscription| matches!(subscription.owner, SubscriptionOwner::Config))
      .map(lua_callback)
      .collect()
  }

  /// Returns the UI node subscriptions that should receive `event`, as
  /// `(node id, setter, callback)`. Subscriptions of destroyed nodes are removed.
  pub fn ui_node_event_handlers(&self, event: &AppEvent) -> Vec<(u64, UiNodeFunctions, Function)> {
    self.reap_ui_releases();
    let tree = self.ui_tree.borrow();
    let mut subscriptions = self.subscriptions.borrow_mut();
    subscriptions.retain(|subscription| match &subscription.owner {
      SubscriptionOwner::Config => true,
      SubscriptionOwner::UiNode { id, .. } => tree.contains_node(*id),
    });
    subscriptions
      .matching(event)
      .into_iter()
      .filter_map(|subscription| match subscription.owner {
        SubscriptionOwner::Config => None,
        SubscriptionOwner::UiNode { id, functions } => Some((id, functions, subscription.function)),
      })
      .collect()
  }

  /// Returns whether a UI node is still in the tree. Dispatch checks this before
  /// each node callback, because an earlier callback may have destroyed the node.
  pub fn ui_node_exists(&self, id: u64) -> bool { self.ui_tree.borrow().contains_node(id) }

  /// Removes subscriptions whose Session, Workspace, or Tab no longer exists in
  /// `snapshot`. Call this after dispatching an event that reports a close.
  pub fn prune_closed_scopes(&self, snapshot: &AppSnapshot) {
    self
      .subscriptions
      .borrow_mut()
      .retain(|subscription| check_scope_exists(&subscription.scope, snapshot).is_ok());
  }

  pub fn set_launch_session(&self, session_name: Option<&str>) -> LuaResult<()> {
    self.launch.set("session", session_name)?;
    Ok(())
  }

  pub fn set_prepared_launch_session(&self, session_name: &str) -> LuaResult<()> {
    self.launch.set("session", session_name)?;
    self.launch.set("create_if_missing", false)?;
    self.launch.set("fail_if_exists", false)?;
    Ok(())
  }

  pub fn render_ui_elements(
    &self,
    area: ratatui::layout::Rect,
    buffer: &mut ratatui::buffer::Buffer,
  ) {
    self.reap_ui_releases();
    self
      .ui_tree
      .borrow_mut()
      .render(area, buffer, &self.styles.borrow());
  }

  pub(crate) fn style_registry(&self) -> std::cell::Ref<'_, StyleRegistry> { self.styles.borrow() }

  pub(crate) fn resolve_style(&self, name: &str) -> Style { self.styles.borrow().resolve(name) }

  pub(crate) fn resolve_style_source(&self, source: &StyleSource) -> Style {
    self.styles.borrow().resolve_source(source)
  }

  pub fn focused_ui(&self) -> Option<u64> {
    self.reap_ui_releases();
    self.ui_tree.borrow().focused_element()
  }

  pub fn focused_ui_captures_input(&self) -> bool {
    self.reap_ui_releases();
    self.ui_tree.borrow().focused_element_captures_input()
  }

  pub fn expire_ui_toasts(&self, now: std::time::Instant) -> bool {
    self.reap_ui_releases();
    let before = capture_ui_lifecycle_state(&self.ui_tree);
    let expired = self.ui_tree.borrow_mut().expire_toasts(now);
    let after = capture_ui_lifecycle_state(&self.ui_tree);
    record_ui_lifecycle_changes(&self.pending_ui_lifecycle, before, after);
    expired
  }

  pub fn focused_ui_binding(&self, key: KeyStroke) -> Option<(u64, Function, Table)> {
    self.reap_ui_releases();
    let id = self.ui_tree.borrow().focused_element()?;
    let handle = self.ui_handles.get::<Option<Table>>(id).ok().flatten()?;
    let keys = handle.get::<Table>("__zmux_ui_keys").ok()?;
    let key_name = crate::input::key_notation::key_stroke_to_string(&key);
    let callback = keys.get::<Option<Function>>(key_name).ok().flatten()?;
    Some((id, callback, handle))
  }

  pub fn focused_ui_on_key(&self) -> Option<(u64, Function, Table)> {
    self.reap_ui_releases();
    let id = self.ui_tree.borrow().focused_element()?;
    let handle = self.ui_handles.get::<Option<Table>>(id).ok().flatten()?;
    let callback = handle
      .get::<Option<Function>>("__zmux_ui_on_key")
      .ok()
      .flatten()?;
    Some((id, callback, handle))
  }

  pub fn focused_ui_on_paste(&self) -> Option<(u64, Function, Table)> {
    self.reap_ui_releases();
    let id = self.ui_tree.borrow().focused_element()?;
    let handle = self.ui_handles.get::<Option<Table>>(id).ok().flatten()?;
    let callback = handle
      .get::<Option<Function>>("__zmux_ui_on_paste")
      .ok()
      .flatten()?;
    Some((id, callback, handle))
  }

  pub fn blur_focused_ui(&self) -> bool {
    self.reap_ui_releases();
    let before = capture_ui_lifecycle_state(&self.ui_tree);
    let blurred = self.ui_tree.borrow_mut().blur_focused();
    let after = capture_ui_lifecycle_state(&self.ui_tree);
    record_ui_lifecycle_changes(&self.pending_ui_lifecycle, before, after);
    blurred
  }

  pub fn dismiss_focused_ui(&self) -> bool {
    self.reap_ui_releases();
    let before = capture_ui_lifecycle_state(&self.ui_tree);
    let dismissed = self.ui_tree.borrow_mut().dismiss_focused_element();
    let after = capture_ui_lifecycle_state(&self.ui_tree);
    record_ui_lifecycle_changes(&self.pending_ui_lifecycle, before, after);
    dismissed
  }

  pub fn flush_ui_lifecycle_callbacks(&self) -> LuaResult<Vec<RuntimeCommand>> {
    if self.reap_ui_releases() {
      self.commands.borrow_mut().push_back(RuntimeCommand::Redraw);
    }
    let was_in_callback = self.in_event_callback.replace(true);
    let mut result = self.drain_ui_lifecycle_callbacks();
    let released = self.reap_ui_releases();
    if released && result.is_ok() {
      self.commands.borrow_mut().push_back(RuntimeCommand::Redraw);
      result = self.drain_ui_lifecycle_callbacks();
    }
    self.in_event_callback.set(was_in_callback);
    if result.is_err() {
      self.commands.borrow_mut().clear();
      self.pending_ui_lifecycle.borrow_mut().clear();
    }
    result?;
    Ok(self.commands.borrow_mut().drain(..).collect())
  }

  fn reap_ui_releases(&self) -> bool {
    let releases: Vec<_> = self.ui_releases.borrow().try_iter().collect();
    if releases.is_empty() {
      return false;
    }
    let before = capture_ui_lifecycle_state(&self.ui_tree);
    let mut tree = self.ui_tree.borrow_mut();
    let mut changed = false;
    for release in releases {
      let released = match release.kind {
        UiHandleKind::Node => tree.release_node_handle(release.id),
        UiHandleKind::Element => tree.release_element_handle(release.id),
      };
      changed |= released;
    }
    drop(tree);
    let after = capture_ui_lifecycle_state(&self.ui_tree);
    record_ui_lifecycle_changes(&self.pending_ui_lifecycle, before, after);
    changed
  }

  pub fn invoke_ui_key_callback(
    &self,
    callback: &Function,
    handle: Table,
    key: crossterm::event::KeyEvent,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    let key_stroke = KeyStroke::from_crossterm(key)
      .ok_or_else(|| mlua::Error::external("unsupported UI key event"))?;
    let key_value = self.lua.create_table()?;
    key_value.set("key", crate::input::key_notation::key_stroke_to_string(&key_stroke))?;
    key_value.set(
      "text",
      crate::input::key_notation::text_character(key).map(|character| character.to_string()),
    )?;
    key_value.set("ctrl", key_stroke.ctrl)?;
    key_value.set("alt", key_stroke.alt)?;
    key_value.set("shift", key_stroke.shift)?;
    key_value.set("is_repeat", key.kind == crossterm::event::KeyEventKind::Repeat)?;
    self.invoke_callback(callback, (handle, key_value))
  }

  pub fn invoke_ui_paste_callback(
    &self,
    callback: &Function,
    handle: Table,
    text: &str,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    self.invoke_callback(callback, (handle, text))
  }

  /// Runs the `on_mouse` callback stored on an element or node handle.
  pub fn invoke_ui_mouse_callback(
    &self,
    id: u64,
    event: UiMouseEvent,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    let Some(handle) = self.ui_handles.get::<Option<Table>>(id)? else {
      return Ok(Vec::new());
    };
    let Some(callback) = handle.get::<Option<Function>>("__zmux_ui_on_mouse")? else {
      return Ok(Vec::new());
    };
    let modifiers = self.lua.create_table()?;
    modifiers.set("shift", event.shift)?;
    modifiers.set("alt", event.alt)?;
    modifiers.set("ctrl", event.ctrl)?;
    let value = self.lua.create_table()?;
    value.set("kind", event.kind)?;
    value.set("button", event.button)?;
    value.set("direction", event.direction)?;
    value.set("modifiers", modifiers)?;
    value.set("row", event.row)?;
    value.set("column", event.column)?;
    self.invoke_callback(&callback, (handle, value))
  }

  /// Returns the topmost UI element or node under a cell, from the last layout.
  pub fn ui_hit_test(&self, column: u16, row: u16) -> Option<UiHit> {
    self.ui_tree.borrow().hit_test(column, row)
  }

  pub fn request_config_reload(&self) { self.reload_requested.set(true); }

  pub fn take_config_reload_request(&self) -> bool { self.reload_requested.replace(false) }

  pub fn take_warnings(&self) -> Vec<String> { std::mem::take(&mut self.warnings.borrow_mut()) }

  pub fn launch_state(&self) -> LuaResult<LaunchState> {
    Ok(LaunchState {
      command: self.launch.get("command")?,
      session_name: self.launch.get("session")?,
      create_if_missing: self.launch.get("create_if_missing")?,
      fail_if_exists: self.launch.get("fail_if_exists")?,
      require_session: self.launch.get("require_session")?,
      picker_query: self.launch.get("picker_query")?,
      working_directory: PathBuf::from(self.launch.get::<String>("working_directory")?),
    })
  }

  /// Runs the callback registered for a created item with its stable id.
  pub fn invoke_created_callback(&self, token: u64, id: &str) -> LuaResult<Vec<RuntimeCommand>> {
    let Some(callback) = self.created_callbacks.take(token) else {
      return Ok(Vec::new());
    };
    self.invoke_callback(&callback, id.to_owned())
  }

  pub fn invoke_event_handler(
    &self,
    callback: &LuaCallback,
    event: &AppEvent,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    let value = self.event_value(event)?;
    self.invoke_callback(&callback.function, value)
  }

  pub fn invoke_ui_node_event_handler(
    &self,
    functions: &UiNodeFunctions,
    callback: &Function,
    event: &AppEvent,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    let handle = self.lua.create_table()?;
    handle.set("set", functions.set.clone())?;
    handle.set("destroy", functions.destroy.clone())?;
    let value = self.event_value(event)?;
    self.invoke_callback(callback, (handle, value))
  }

  pub fn invoke_key_callback(&self, callback: &Function) -> LuaResult<Vec<RuntimeCommand>> {
    self.invoke_callback(callback, ())
  }

  pub fn notify_error(&self, message: &str) -> LuaResult<Vec<RuntimeCommand>> {
    self.notify(message, "err")
  }

  pub fn notify_warning(&self, message: &str) -> LuaResult<Vec<RuntimeCommand>> {
    self.notify(message, "warn")
  }

  fn notify(&self, message: &str, level: &str) -> LuaResult<Vec<RuntimeCommand>> {
    let command: Table = self.lua.globals().get("cmd")?;
    let ui: Table = command.get("ui")?;
    let notify: Function = ui.get("notify")?;
    let options = self.lua.create_table()?;
    options.set("level", level)?;
    self.invoke_callback(&notify, (message, options))
  }

  fn drain_ui_lifecycle_callbacks(&self) -> LuaResult<()> {
    for _ in 0..MAX_UI_LIFECYCLE_CALLBACKS {
      let event = self.pending_ui_lifecycle.borrow_mut().pop_front();
      let Some(event) = event else {
        return Ok(());
      };
      let Some(handle) = self
        .ui_handles
        .get::<Option<Table>>(event.element_id)
        .ok()
        .flatten()
      else {
        continue;
      };
      let callback = handle
        .get::<Option<Function>>(event.kind.callback_field())
        .ok()
        .flatten();
      if let Some(callback) = callback {
        callback.call::<()>(handle)?;
      }
    }
    if self.pending_ui_lifecycle.borrow().is_empty() {
      Ok(())
    } else {
      Err(mlua::Error::external("UI Element lifecycle callback loop exceeded its safety limit"))
    }
  }

  fn invoke_callback<A: mlua::IntoLuaMulti>(
    &self,
    callback: &Function,
    args: A,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    if self.reap_ui_releases() {
      self.commands.borrow_mut().push_back(RuntimeCommand::Redraw);
    }
    self.in_event_callback.set(true);
    let mut result = callback.call::<()>(args);
    if result.is_ok() {
      result = self.drain_ui_lifecycle_callbacks();
    }
    let released = self.reap_ui_releases();
    if released && result.is_ok() {
      self.commands.borrow_mut().push_back(RuntimeCommand::Redraw);
      result = self.drain_ui_lifecycle_callbacks();
    }
    self.in_event_callback.set(false);
    if result.is_err() {
      self.commands.borrow_mut().clear();
      self.pending_ui_lifecycle.borrow_mut().clear();
    }
    result?;
    Ok(self.commands.borrow_mut().drain(..).collect())
  }

  /// Replaces the Session summaries that `cmd.session.list()` returns.
  pub fn set_session_summaries(&self, summaries: &[HeadlessSession]) {
    *self.session_summaries.borrow_mut() = summaries.to_vec();
  }

  pub fn set_server_endpoint(&self, endpoint: Option<Endpoint>) {
    *self.server_endpoint.borrow_mut() = endpoint;
  }

  /// Opens the Lua Session picker with an optional initial fuzzy query.
  /// Without a callback, the Lua default focuses the chosen Session.
  pub fn open_session_picker(
    &self,
    callback: Option<Function>,
    query: Option<&str>,
  ) -> LuaResult<Vec<RuntimeCommand>> {
    let command: Table = self.lua.globals().get("cmd")?;
    let session: Table = command.get("session")?;
    let ui: Table = session.get("ui")?;
    let session_pick: Function = ui.get("pick")?;
    let options = self.lua.create_table()?;
    options.set("query", query)?;
    self.invoke_callback(&session_pick, (callback, options))
  }

  /// Opens the Session picker and records the chosen name, or nil on Escape,
  /// so the caller can await it.
  pub fn start_session_picker(
    &self,
    query: Option<&str>,
  ) -> LuaResult<(StringPickerCompletion, Vec<RuntimeCommand>)> {
    let completed = Rc::new(Cell::new(false));
    let selected = Rc::new(RefCell::new(None));
    let completed_callback = Rc::clone(&completed);
    let selected_callback = Rc::clone(&selected);
    let callback = self.lua.create_function(move |_, value: Option<String>| {
      *selected_callback.borrow_mut() = value;
      completed_callback.set(true);
      Ok(())
    })?;
    let commands = self.open_session_picker(Some(callback), query)?;
    Ok((
      StringPickerCompletion {
        completed,
        selected,
      },
      commands,
    ))
  }

  pub fn sync_options(&self) -> LuaResult<UiOptions> {
    self.reap_ui_releases();
    let (top_bars, bottom_bars) = self.ui_tree.borrow().bar_counts();
    let Some(ui) = self.options.get::<Option<Table>>("ui")? else {
      return Ok(UiOptions {
        top_bars,
        bottom_bars,
        ..UiOptions::default()
      });
    };
    let which = ui.get::<Option<Table>>("which")?;
    let pty = ui.get::<Option<Table>>("pty")?;
    Ok(UiOptions {
      top_bars,
      bottom_bars,
      which: read_which_key(which.as_ref())?,
      pty: read_pty(pty.as_ref())?,
    })
  }

  pub fn render_ui_bars(
    &self,
    top: ratatui::layout::Rect,
    bottom: ratatui::layout::Rect,
    buffer: &mut ratatui::buffer::Buffer,
  ) {
    self.reap_ui_releases();
    self
      .ui_tree
      .borrow_mut()
      .render_bars(top, bottom, buffer, &self.styles.borrow());
  }

  fn event_value(&self, event: &AppEvent) -> LuaResult<Table> {
    let value = self.lua.create_table()?;
    value.set("name", canonical_event_name(&event.name).unwrap_or(&event.name))?;
    value.set("session_number", event.session_number.clone())?;
    value.set("session_id", event.session_id.map(|id| id.to_string()))?;
    value.set("workspace_id", event.workspace_id.map(|id| id.to_string()))?;
    value.set("workspace_index", event.workspace_index)?;
    value.set("previous_workspace_id", event.previous_workspace_id.map(|id| id.to_string()))?;
    value.set("workspace_name", event.workspace_name.clone())?;
    value.set("workspace_directory", event.workspace_directory.as_deref())?;
    value.set("tab_id", event.tab_id.map(|id| id.to_string()))?;
    value.set("index", event.index)?;
    value.set("previous_index", event.previous_index)?;
    value.set("process", event.process.clone())?;
    value.set("tab_name", event.tab_name.clone())?;
    value.set("directory", tab_directory(event.directory.as_deref()))?;
    value.set("exit_code", event.exit_code)?;
    value.set("rows", event.rows)?;
    value.set("columns", event.columns)?;
    value.set("active", event.active)?;
    value.set("program_status", match &event.program_status {
      Some(status) => Value::Table(program_status_to_lua(&self.lua, status)?),
      None => Value::Nil,
    })?;
    Ok(value)
  }
}

/// Converts a Tab's working directory to the string exposed to Lua.
fn tab_directory(directory: Option<&Path>) -> Option<String> {
  directory.map(|directory| directory.to_string_lossy().into_owned())
}

fn lua_callback(subscription: EventSubscription) -> LuaCallback {
  LuaCallback {
    function: subscription.function,
    await_completion: subscription.await_completion,
  }
}

impl Default for UiOptions {
  fn default() -> Self {
    Self {
      top_bars: 0,
      bottom_bars: 0,
      which: WhichKeyOptions {
        max_columns: 7,
        max_height: WhichKeyHeight::Percent(55),
      },
      pty: PtyOptions {
        border: DrawerBorder::Plain,
        border_style: StyleSource::Group("Pty.Border".to_owned()),
      },
    }
  }
}

fn read_pty(pty: Option<&Table>) -> LuaResult<PtyOptions> {
  let defaults = PtyOptions {
    border: DrawerBorder::Plain,
    border_style: StyleSource::Group("Pty.Border".to_owned()),
  };
  let Some(pty) = pty else {
    return Ok(defaults);
  };
  let border = match pty.get::<Value>("border")? {
    Value::Nil => defaults.border,
    value => parse_drawer_border(value)?,
  };
  let border_style = pty
    .get::<Value>("border_style")
    .and_then(parse_optional_style_source)?
    .unwrap_or(defaults.border_style);
  Ok(PtyOptions {
    border,
    border_style,
  })
}

fn read_which_key(which: Option<&Table>) -> LuaResult<WhichKeyOptions> {
  let defaults = WhichKeyOptions {
    max_columns: 7,
    max_height: WhichKeyHeight::Percent(55),
  };
  let Some(which) = which else {
    return Ok(defaults);
  };
  let max_columns = which
    .get::<Option<usize>>("maxcolumns")?
    .unwrap_or(defaults.max_columns)
    .max(1);
  let max_height = match which.get::<Option<Value>>("maxheight")? {
    None | Some(Value::Nil) => defaults.max_height,
    Some(Value::Integer(rows)) if rows >= 0 => WhichKeyHeight::Rows(rows as u16),
    Some(Value::Number(rows)) if rows >= 0.0 => WhichKeyHeight::Rows(rows as u16),
    Some(Value::String(value)) => {
      let value = value.to_string_lossy();
      let Some(percent) = value.strip_suffix('%') else {
        let rows = value.parse::<u16>().map_err(|_| {
          mlua::Error::external("opt.which.maxheight must be rows or a percentage string")
        })?;
        return Ok(WhichKeyOptions {
          max_columns,
          max_height: WhichKeyHeight::Rows(rows),
        });
      };
      WhichKeyHeight::Percent(
        percent.trim().parse::<u16>().map_err(|_| {
          mlua::Error::external("opt.which.maxheight percentage must be an integer")
        })?,
      )
    }
    Some(_) => {
      return Err(mlua::Error::external("opt.which.maxheight must be rows or a percentage string"));
    }
  };
  Ok(WhichKeyOptions {
    max_columns,
    max_height,
  })
}

fn parse_style(value: Value) -> LuaResult<Option<Style>> {
  let Value::Table(table) = value else {
    return if matches!(value, Value::Nil) {
      Ok(None)
    } else {
      Err(mlua::Error::external("style must return a style table"))
    };
  };
  let mut style = Style::default();
  if let Some(fg) = table.get::<Option<Value>>("fg")? {
    style = style.fg(parse_color(fg)?);
  }
  if let Some(bg) = table.get::<Option<Value>>("bg")? {
    style = style.bg(parse_color(bg)?);
  }
  let mut modifiers = Modifier::empty();
  if table.get::<Option<bool>>("bold")?.unwrap_or(false) {
    modifiers.insert(Modifier::BOLD);
  }
  if table.get::<Option<bool>>("italic")?.unwrap_or(false) {
    modifiers.insert(Modifier::ITALIC);
  }
  if table.get::<Option<bool>>("underline")?.unwrap_or(false) {
    modifiers.insert(Modifier::UNDERLINED);
  }
  if table.get::<Option<bool>>("reverse")?.unwrap_or(false) {
    modifiers.insert(Modifier::REVERSED);
  }
  let mut removals = Modifier::empty();
  if let Some(remove) = table.get::<Option<Table>>("remove")? {
    for value in remove.sequence_values::<String>() {
      match value?.as_str() {
        "bold" => removals.insert(Modifier::BOLD),
        "italic" => removals.insert(Modifier::ITALIC),
        "underline" => removals.insert(Modifier::UNDERLINED),
        "reverse" => removals.insert(Modifier::REVERSED),
        value => return Err(mlua::Error::external(format!("unknown style modifier '{value}'"))),
      };
    }
  }
  Ok(Some(style.add_modifier(modifiers).remove_modifier(removals)))
}

fn parse_style_definition(value: Value) -> LuaResult<StyleDefinition> {
  let Value::Table(table) = value else {
    return Err(mlua::Error::external("style group definitions must be tables"));
  };
  if !matches!(table.get::<Value>("remove")?, Value::Nil) {
    return Err(mlua::Error::external(
      "style group definitions use boolean modifiers instead of 'remove'",
    ));
  }
  Ok(StyleDefinition {
    fg: parse_color_attribute(table.get::<Value>("fg")?)?,
    bg: parse_color_attribute(table.get::<Value>("bg")?)?,
    bold: parse_bool_attribute(table.get::<Value>("bold")?)?,
    italic: parse_bool_attribute(table.get::<Value>("italic")?)?,
    underline: parse_bool_attribute(table.get::<Value>("underline")?)?,
    reverse: parse_bool_attribute(table.get::<Value>("reverse")?)?,
  })
}

fn parse_style_definition_patch(value: Value) -> LuaResult<StyleDefinitionPatch> {
  let Value::Table(table) = value else {
    return Err(mlua::Error::external("style group definitions must be tables"));
  };
  if !matches!(table.get::<Value>("remove")?, Value::Nil) {
    return Err(mlua::Error::external(
      "style group definitions use boolean modifiers instead of 'remove'",
    ));
  }
  Ok(StyleDefinitionPatch {
    fg: parse_color_patch(table.get::<Value>("fg")?),
    bg: parse_color_patch(table.get::<Value>("bg")?),
    bold: parse_bool_patch(table.get::<Value>("bold")?),
    italic: parse_bool_patch(table.get::<Value>("italic")?),
    underline: parse_bool_patch(table.get::<Value>("underline")?),
    reverse: parse_bool_patch(table.get::<Value>("reverse")?),
  })
}

fn parse_color_attribute(value: Value) -> LuaResult<Option<ColorSource>> {
  if matches!(value, Value::Nil) {
    return Ok(None);
  }
  parse_color_attribute_value(value)
    .map(Some)
    .map_err(mlua::Error::external)
}

fn parse_color_attribute_value(value: Value) -> Result<ColorSource, String> {
  match value {
    Value::UserData(value) => {
      let reference = value
        .borrow::<StyleGroupReference>()
        .map_err(|_| "style color reference must come from cmd.style.ref(group_name)".to_owned())?;
      Ok(ColorSource::Group(reference.0.clone()))
    }
    value => parse_palette_color(value).map(|definition| match definition {
      ColorDefinition::Value(color) => ColorSource::Value(color),
      ColorDefinition::Reference(name) => ColorSource::Color(name),
    }),
  }
}

fn parse_color_patch(value: Value) -> Option<Result<ColorSource, String>> {
  if matches!(value, Value::Nil) {
    None
  } else {
    Some(parse_color_attribute_value(value))
  }
}

fn parse_bool_attribute(value: Value) -> LuaResult<Option<StyleAttribute<bool>>> {
  match value {
    Value::Nil => Ok(None),
    Value::Boolean(value) => Ok(Some(StyleAttribute::Value(value))),
    Value::UserData(value) => {
      Ok(Some(StyleAttribute::Reference(value.borrow::<StyleGroupReference>()?.0.clone())))
    }
    _ => {
      Err(mlua::Error::external("style modifiers must be booleans or cmd.style.ref(group_name)"))
    }
  }
}

fn parse_bool_patch(value: Value) -> Option<Result<StyleAttribute<bool>, String>> {
  match value {
    Value::Nil => None,
    Value::Boolean(value) => Some(Ok(StyleAttribute::Value(value))),
    Value::UserData(value) => Some(
      value
        .borrow::<StyleGroupReference>()
        .map(|reference| StyleAttribute::Reference(reference.0.clone()))
        .map_err(|_| {
          "style modifier reference must come from cmd.style.ref(group_name)".to_owned()
        }),
    ),
    _ => Some(Err("style modifiers must be booleans or cmd.style.ref(group_name)".to_owned())),
  }
}

fn parse_theme_colors(
  table: &Table,
) -> LuaResult<HashMap<String, Result<ColorDefinition, String>>> {
  table
    .clone()
    .pairs::<Value, Value>()
    .map(|entry| {
      let (name, definition) = entry?;
      let Value::String(name) = name else {
        return Err(mlua::Error::external("theme color names must be strings"));
      };
      Ok((name.to_string_lossy(), parse_palette_color(definition)))
    })
    .collect()
}

fn parse_theme_groups(table: &Table) -> LuaResult<HashMap<String, StyleDefinitionPatch>> {
  table
    .clone()
    .pairs::<Value, Value>()
    .map(|entry| {
      let (name, definition) = entry?;
      let Value::String(name) = name else {
        return Err(mlua::Error::external("theme group names must be strings"));
      };
      Ok((name.to_string_lossy(), parse_style_definition_patch(definition)?))
    })
    .collect()
}

fn parse_palette_color(value: Value) -> Result<ColorDefinition, String> {
  match value {
    Value::Integer(index) if (0..=255).contains(&index) => {
      Ok(ColorDefinition::Value(Color::Indexed(index as u8)))
    }
    Value::String(value) => {
      let value = value.to_string_lossy();
      if let Some(hex) = value.strip_prefix('#') {
        return parse_hex_color(hex)
          .map(ColorDefinition::Value)
          .ok_or_else(|| format!("invalid color '{value}'"));
      }
      if value.trim().is_empty() {
        Err("color name must not be empty".to_owned())
      } else {
        Ok(ColorDefinition::Reference(value))
      }
    }
    _ => Err("color must be a color name, RGB hex string, or palette index 0..255".to_owned()),
  }
}

fn parse_hex_color(hex: &str) -> Option<Color> {
  if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
    return None;
  }
  let red = u8::from_str_radix(&hex[0..2], 16).ok()?;
  let green = u8::from_str_radix(&hex[2..4], 16).ok()?;
  let blue = u8::from_str_radix(&hex[4..6], 16).ok()?;
  Some(Color::Rgb(red, green, blue))
}

fn parse_color(value: Value) -> LuaResult<Color> {
  match value {
    Value::Integer(index) if (0..=255).contains(&index) => Ok(Color::Indexed(index as u8)),
    Value::String(value) => {
      let value = value.to_string_lossy();
      let named = match value.as_str() {
        "reset" => Some(Color::Reset),
        "black" => Some(Color::Black),
        "red" => Some(Color::Red),
        "green" => Some(Color::Green),
        "yellow" => Some(Color::Yellow),
        "blue" => Some(Color::Blue),
        "magenta" => Some(Color::Magenta),
        "cyan" => Some(Color::Cyan),
        "gray" | "grey" => Some(Color::Gray),
        "dark_gray" | "dark_grey" => Some(Color::DarkGray),
        "white" => Some(Color::White),
        _ => None,
      };
      if let Some(color) = named {
        return Ok(color);
      }
      if let Some(hex) = value.strip_prefix('#')
        && let Some(color) = parse_hex_color(hex)
      {
        return Ok(color);
      }
      Err(mlua::Error::external(format!("invalid color '{value}'")))
    }
    _ => Err(mlua::Error::external(
      "color must be a named color, RGB hex string, or palette index 0..255",
    )),
  }
}

pub fn load_config(source: &str) -> LuaResult<AppConfig> {
  load_config_with_context(source, &[], LaunchState::default())
}

fn register_embedded_lua_modules(lua: &Lua) -> LuaResult<()> {
  let package = lua.globals().get::<Table>("package")?;
  let preload = package.get::<Table>("preload")?;
  for &(module_name, source) in EMBEDDED_LUA_MODULES {
    let chunk_name = format!("@embedded/lua/{module_name}.lua");
    let loader = lua.create_function(move |lua, _: Value| {
      lua
        .load(source)
        .set_name(chunk_name.clone())
        .eval::<Value>()
    })?;
    preload.set(module_name, loader)?;
  }
  Ok(())
}

fn register_import_api(lua: &Lua, root_path: Option<&Path>) -> LuaResult<()> {
  let root_path = root_path.map(Path::to_path_buf);
  let require = lua.globals().get::<Function>("require")?;
  let package = lua.globals().get::<Table>("package")?;
  if let Some(root_path) = root_path.as_deref() {
    let directory = root_path.parent().unwrap_or_else(|| Path::new("."));
    let module_pattern = directory.join("?.lua");
    let init_pattern = directory.join("?/init.lua");
    let existing_path = package.get::<String>("path")?;
    package.set(
      "path",
      format!("{};{};{existing_path}", module_pattern.display(), init_pattern.display()),
    )?;
  }
  let preload = package.get::<Table>("preload")?;
  let import = lua.create_function(move |lua, module_name: String| {
    let Some(relative_name) = module_name.strip_prefix("./") else {
      return require
        .call::<Value>(module_name.as_str())
        .map_err(|error| {
          mlua::Error::external(format!("while importing module '{module_name}': {error}"))
        });
    };
    let relative_name = relative_name.to_owned();
    let relative_path = relative_module_path(&relative_name)?;
    let importer = importing_file_path(lua, root_path.as_deref())?;
    let module_path = importer
      .parent()
      .unwrap_or_else(|| Path::new("."))
      .join(relative_path);
    let identity = module_path.canonicalize().map_err(|error| {
      mlua::Error::external(format!(
        "could not resolve relative module './{relative_name}' from {}: {error}",
        importer.display()
      ))
    })?;
    let identifier = format!("\u{1f}zmux-relative:{}", identity.display());
    if matches!(preload.get::<Value>(identifier.as_str())?, Value::Nil) {
      let module_path = module_path.clone();
      let imported_name = module_name.clone();
      let loader = lua.create_function(move |lua, _: Value| {
        let source = std::fs::read_to_string(&module_path).map_err(|error| {
          mlua::Error::external(format!("could not read {}: {error}", module_path.display()))
        })?;
        lua
          .load(&source)
          .set_name(format!("@{}", module_path.display()))
          .into_function()?
          .call::<Value>(imported_name.as_str())
      })?;
      preload.set(identifier.as_str(), loader)?;
    }
    require.call::<Value>(identifier).map_err(|error| {
      mlua::Error::external(format!(
        "while importing '{module_name}' from {}: {error}",
        importer.display()
      ))
    })
  })?;
  lua.globals().set("import", import)
}

fn relative_module_path(module_name: &str) -> LuaResult<PathBuf> {
  if module_name.is_empty() {
    return Err(mlua::Error::external("relative module name cannot be empty"));
  }
  let mut path = PathBuf::new();
  for component in module_name.split('.') {
    if component.is_empty()
      || !component
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
    {
      return Err(mlua::Error::external(format!(
        "invalid relative module name './{module_name}'; expected a dot-separated module name"
      )));
    }
    path.push(component);
  }
  path.set_extension("lua");
  Ok(path)
}

fn importing_file_path(lua: &Lua, root_path: Option<&Path>) -> LuaResult<PathBuf> {
  let source_path = lua
    .inspect_stack(1, |debug| debug.source().source.map(|source| source.into_owned()))
    .flatten()
    .and_then(|source| source.strip_prefix('@').map(PathBuf::from));
  if let Some(path) = source_path {
    return absolute_path(&path).map_err(|error| {
      mlua::Error::external(format!("could not resolve importing file {}: {error}", path.display()))
    });
  }
  root_path.map(Path::to_path_buf).ok_or_else(|| {
    mlua::Error::external("relative imports require a file-backed configuration or module")
  })
}

fn absolute_path(path: &Path) -> std::io::Result<PathBuf> {
  if path.is_absolute() {
    Ok(path.to_path_buf())
  } else {
    Ok(std::env::current_dir()?.join(path))
  }
}

fn is_hidden_entry(name: &str, metadata: &std::fs::Metadata) -> bool {
  if name.starts_with('.') {
    return true;
  }
  #[cfg(windows)]
  {
    use std::os::windows::fs::MetadataExt;

    const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
    metadata.file_attributes() & FILE_ATTRIBUTE_HIDDEN != 0
  }
  #[cfg(not(windows))]
  {
    let _ = metadata;
    false
  }
}

fn register_fs_api(lua: &Lua, fs: &Table) -> LuaResult<()> {
  fs.set(
    "read_dir",
    lua.create_function(|lua, (path, options): (String, Option<Table>)| {
      let directory = PathBuf::from(path);
      if !directory.is_absolute() {
        return Err(mlua::Error::external("cmd.fs.read_dir path must be absolute"));
      }
      let dirs_only = options
        .as_ref()
        .map(|options| options.get::<Option<bool>>("dirs_only"))
        .transpose()?
        .flatten()
        .unwrap_or(false);
      let show_hidden = options
        .as_ref()
        .map(|options| options.get::<Option<bool>>("show_hidden"))
        .transpose()?
        .flatten()
        .unwrap_or(false);
      let directory_entries = std::fs::read_dir(&directory).map_err(|error| {
        mlua::Error::external(format!("could not read directory {}: {error}", directory.display()))
      })?;
      let mut entries = Vec::new();
      for entry in directory_entries {
        let entry = entry.map_err(|error| {
          mlua::Error::external(format!(
            "could not read an entry in {}: {error}",
            directory.display()
          ))
        })?;
        let name = entry.file_name().into_string().map_err(|_| {
          mlua::Error::external(format!(
            "directory {} contains an entry whose name is not valid UTF-8",
            directory.display()
          ))
        })?;
        let entry_path = entry.path();
        let metadata = entry.metadata().map_err(|error| {
          mlua::Error::external(format!("could not inspect {}: {error}", entry_path.display()))
        })?;
        let is_dir = metadata.is_dir();
        if (!show_hidden && is_hidden_entry(&name, &metadata)) || (dirs_only && !is_dir) {
          continue;
        }
        let path = entry_path
          .into_os_string()
          .into_string()
          .map_err(|_| mlua::Error::external("directory entry path is not valid UTF-8"))?;
        entries.push((name, path, is_dir, metadata.is_file()));
      }
      entries.sort_by(|left, right| left.0.cmp(&right.0));
      let result = lua.create_table_with_capacity(entries.len(), 0)?;
      for (index, (name, path, is_dir, is_file)) in entries.into_iter().enumerate() {
        let entry = lua.create_table()?;
        entry.set("name", name)?;
        entry.set("path", path)?;
        entry.set("is_dir", is_dir)?;
        entry.set("is_file", is_file)?;
        result.set(index + 1, entry)?;
      }
      Ok(result)
    })?,
  )?;
  fs.set(
    "parent",
    lua.create_function(|_, path: String| {
      let path = PathBuf::from(path);
      if !path.is_absolute() {
        return Err(mlua::Error::external("cmd.fs.parent path must be absolute"));
      }
      Ok(
        path
          .parent()
          .map(|parent| parent.to_string_lossy().into_owned()),
      )
    })?,
  )
}

fn create_weak_table(lua: &Lua, mode: &str) -> LuaResult<Table> {
  let table = lua.create_table()?;
  let metatable = lua.create_table()?;
  metatable.set("__mode", mode)?;
  table.set_metatable(Some(metatable))?;
  Ok(table)
}

pub fn load_config_with_context(
  source: &str,
  arguments: &[String],
  initial_launch: LaunchState,
) -> LuaResult<AppConfig> {
  load_config_with_source_path(source, arguments, initial_launch, None)
}

fn load_config_with_source_path(
  source: &str,
  arguments: &[String],
  initial_launch: LaunchState,
  source_path: Option<&Path>,
) -> LuaResult<AppConfig> {
  let lua = Lua::new();
  let keymap = Rc::new(RefCell::new(KeyMap::default()));
  let snapshot = Rc::new(RefCell::new(AppSnapshot::default()));
  let session_summaries = Rc::new(RefCell::new(Vec::<HeadlessSession>::new()));
  let created_callbacks = Rc::new(CreatedCallbacks::default());
  let subscriptions = Rc::new(RefCell::new(EventSubscriptions::default()));
  let commands = Rc::new(RefCell::new(VecDeque::<RuntimeCommand>::new()));
  let warnings = Rc::new(RefCell::new(Vec::<String>::new()));
  let in_event_callback = Rc::new(Cell::new(false));
  let ui_tree = Rc::new(RefCell::new(UiTree::default()));
  let pending_ui_lifecycle = Rc::new(RefCell::new(VecDeque::new()));
  let styles = Rc::new(RefCell::new(StyleRegistry::default()));
  let ui_handles = create_weak_table(&lua, "v")?;
  let ui_leases = create_weak_table(&lua, "k")?;
  let (ui_release_sender, ui_releases) = std::sync::mpsc::channel();
  let config_loading = Rc::new(Cell::new(true));
  let globals = lua.create_table()?;
  lua.globals().set("g", globals.clone())?;
  lua.globals().set("global", globals.clone())?;
  lua.globals().set("inf", lua.create_table()?)?;
  let zmux = lua.create_table()?;
  zmux.set("version", env!("CARGO_PKG_VERSION"))?;
  zmux.set("config_api_version", CONFIG_API_VERSION)?;
  lua.globals().set("zmux", zmux)?;
  let arguments_table = lua.create_table_with_capacity(arguments.len(), 0)?;
  for (index, argument) in arguments.iter().enumerate() {
    arguments_table.set(index + 1, argument.as_str())?;
  }
  lua.globals().set("args", arguments_table)?;
  let launch = lua.create_table()?;
  launch.set("command", initial_launch.command)?;
  launch.set("session", initial_launch.session_name)?;
  launch.set("create_if_missing", initial_launch.create_if_missing)?;
  launch.set("fail_if_exists", initial_launch.fail_if_exists)?;
  launch.set("require_session", initial_launch.require_session)?;
  launch.set("picker_query", initial_launch.picker_query)?;
  launch.set("working_directory", initial_launch.working_directory.to_string_lossy().as_ref())?;
  lua.globals().set("launch", launch.clone())?;

  let bind = {
    let keymap = Rc::clone(&keymap);
    let config_loading = Rc::clone(&config_loading);
    lua.create_function(move |_, (key, callback, options): (String, Value, Option<Table>)| {
      if !config_loading.get() {
        return Err(mlua::Error::external(
          "cmd.key.bind is only available while loading configuration",
        ));
      }
      let sequence = parse_key_notation(&key).map_err(mlua::Error::external)?;
      if matches!(callback, Value::Nil) {
        keymap.borrow_mut().unbind(&sequence);
        return Ok(());
      }
      let Value::Function(callback) = callback else {
        return Err(mlua::Error::external("cmd.key.bind callback must be a function or nil"));
      };
      let desc = options
        .map(|options| options.get::<Option<String>>("desc"))
        .transpose()?
        .flatten();
      keymap
        .borrow_mut()
        .bind(sequence, callback, desc)
        .map_err(mlua::Error::external)
    })?
  };
  let on = {
    let subscriptions = Rc::clone(&subscriptions);
    let snapshot = Rc::clone(&snapshot);
    let config_loading = Rc::clone(&config_loading);
    let in_event_callback = Rc::clone(&in_event_callback);
    lua.create_function(
      move |lua, (events, callback, options): (Value, Function, Option<Table>)| {
        ensure_ui_mutation_context(&config_loading, &in_event_callback)?;
        let registration =
          parse_event_registration(events, callback, options, &snapshot.borrow(), true)?;
        let id = insert_registration(
          &mut subscriptions.borrow_mut(),
          registration,
          SubscriptionOwner::Config,
        );
        let unsubscribe = {
          let subscriptions = Rc::clone(&subscriptions);
          lua.create_function(move |_, _: Value| {
            subscriptions.borrow_mut().remove(id);
            Ok(())
          })?
        };
        let handle = lua.create_table()?;
        handle.set("unsubscribe", unsubscribe)?;
        Ok(handle)
      },
    )?
  };
  let cmd = lua.create_table()?;
  let key = lua.create_table()?;
  key.set("bind", bind)?;
  let event = lua.create_table()?;
  event.set("on", on)?;
  let ui = lua.create_table()?;
  let style = lua.create_table()?;
  let config_api = lua.create_table()?;
  let client = lua.create_table()?;
  let server = lua.create_table()?;
  let session = lua.create_table()?;
  let workspace = lua.create_table()?;
  let tab = lua.create_table()?;
  let fs = lua.create_table()?;
  let pre_attach = lua.create_table()?;
  let server_endpoint = Rc::new(RefCell::new(None::<Endpoint>));
  cmd.set("key", key)?;
  cmd.set("event", event)?;
  cmd.set("ui", ui.clone())?;
  cmd.set("style", style.clone())?;
  cmd.set("config", config_api.clone())?;
  cmd.set("client", client.clone())?;
  cmd.set("server", server.clone())?;
  cmd.set("session", session.clone())?;
  cmd.set("workspace", workspace.clone())?;
  cmd.set("tab", tab.clone())?;
  cmd.set("fs", fs.clone())?;
  cmd.set("pre_attach", pre_attach.clone())?;
  register_fs_api(&lua, &fs)?;
  register_pre_attach_api(
    &lua,
    &pre_attach,
    &launch,
    &commands,
    &in_event_callback,
    &created_callbacks,
    &server_endpoint,
  )?;
  let ui_api = UiApiContext {
    tree: Rc::clone(&ui_tree),
    handles: ui_handles.clone(),
    leases: ui_leases.clone(),
    release_sender: ui_release_sender,
    snapshot: Rc::clone(&snapshot),
    subscriptions: Rc::clone(&subscriptions),
    pending_ui_lifecycle: Rc::clone(&pending_ui_lifecycle),
    commands: Rc::clone(&commands),
    warnings: Rc::clone(&warnings),
    config_loading: Rc::clone(&config_loading),
    in_callback: Rc::clone(&in_event_callback),
  };
  register_ui_api(&lua, &ui, &ui_api)?;
  register_style_api(
    &lua,
    &style,
    &styles,
    &commands,
    &config_loading,
    &in_event_callback,
    &warnings,
  )?;
  register_command(
    &lua,
    &config_api,
    &commands,
    &in_event_callback,
    "reload",
    RuntimeCommand::ReloadConfig,
  )?;
  register_command(&lua, &ui, &commands, &in_event_callback, "redraw", RuntimeCommand::Redraw)?;
  register_command(&lua, &client, &commands, &in_event_callback, "detach", RuntimeCommand::Detach)?;
  register_command(
    &lua,
    &server,
    &commands,
    &in_event_callback,
    "stop",
    RuntimeCommand::StopServer,
  )?;
  let session_ui = lua.create_table()?;
  let workspace_ui = lua.create_table()?;
  let tab_ui = lua.create_table()?;
  session.set("ui", session_ui)?;
  workspace.set("ui", workspace_ui)?;
  tab.set("ui", tab_ui)?;

  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let launch = launch.clone();
    let created_callbacks = Rc::clone(&created_callbacks);
    session.set(
      "create",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let name = option_string(&options, "name")?;
        let workspace_name = option_string(&options, "workspace_name")?;
        let working_directory =
          if let Some(directory) = option_string(&options, "working_directory")? {
            PathBuf::from(directory)
          } else {
            let globals: Table = lua.globals().get("g")?;
            if let Some(workspace) = globals.get::<Option<Table>>("active_workspace")? {
              PathBuf::from(workspace.get::<String>("working_directory")?)
            } else {
              PathBuf::from(launch.get::<String>("working_directory")?)
            }
          };
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::CreateSession {
            name,
            working_directory,
            workspace_name,
            callback: created_callbacks.register_optional(option_callback(&options)?),
          });
        Ok(())
      })?,
    )?;
  }
  {
    let session_summaries = Rc::clone(&session_summaries);
    let server_endpoint = Rc::clone(&server_endpoint);
    session.set(
      "list",
      lua.create_function(move |lua, ()| {
        let endpoint = server_endpoint.borrow().clone();
        if let Some(endpoint) = endpoint {
          match crate::headless::send_request(&endpoint, HeadlessRequest::SessionList)
            .map_err(mlua::Error::external)?
          {
            HeadlessResult::Sessions(items) => {
              return summaries_to_lua(lua, &items, session_summary_to_lua);
            }
            _ => {
              return Err(mlua::Error::external("unexpected Session list response"));
            }
          }
        }
        let summaries = session_summaries.borrow();
        summaries_to_lua(lua, &summaries, session_summary_to_lua)
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    session.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let name = option_string(&options, "name")?
          .ok_or_else(|| mlua::Error::external("cmd.session.update requires 'name'"))?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::RenameSession {
            id: resolve_command_id(&options, &snapshot, "session")?,
            name,
          });
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    session.set(
      "remove",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::KillSession {
            id: resolve_command_id(&options, &snapshot, "session")?,
          });
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    session.set(
      "focus",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let id = option_id(&options, "id")?;
        let name = option_string(&options, "name")?;
        let command = match (id, name) {
          (Some(id), None) => RuntimeCommand::SwitchSessionById(id),
          (None, Some(name)) => RuntimeCommand::SwitchSession(name),
          _ => {
            return Err(mlua::Error::external(
              "cmd.session.focus requires exactly one of id or name",
            ));
          }
        };
        commands.borrow_mut().push_back(command);
        Ok(())
      })?,
    )?;
  }
  register_command(
    &lua,
    &session,
    &commands,
    &in_event_callback,
    "last",
    RuntimeCommand::LastSession,
  )?;

  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let created_callbacks = Rc::clone(&created_callbacks);
    workspace.set(
      "create",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let working_directory = option_string(&options, "working_directory")?.ok_or_else(|| {
          mlua::Error::external("Workspace creation requires 'working_directory'")
        })?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::CreateWorkspace {
            session_id: option_id(&options, "session")?,
            working_directory: working_directory.into(),
            name: option_string(&options, "name")?,
            focus: option_focus(&options, true)?,
            callback: created_callbacks.register_optional(option_callback(&options)?),
          });
        Ok(())
      })?,
    )?;
  }
  {
    let snapshot = Rc::clone(&snapshot);
    workspace.set(
      "list",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let session_id = option_id(&options, "session")?;
        let snapshot = snapshot.borrow();
        let session = snapshot
          .session
          .as_ref()
          .filter(|session| session_id.is_none_or(|id| id == session.id));
        let Some(session) = session else {
          return Err(mlua::Error::external(
            "only the active Session's Workspaces are available in this Client snapshot",
          ));
        };
        let values = lua.create_table_with_capacity(session.workspaces.len(), 0)?;
        for (index, workspace) in session.workspaces.iter().enumerate() {
          let value = lua.create_table()?;
          value.set("id", workspace.id.to_string())?;
          value.set("name", workspace.name.as_str())?;
          value.set("working_directory", workspace.working_directory.to_string_lossy().as_ref())?;
          value.set("selected", session.active_workspace_id == workspace.id)?;
          values.set(index + 1, value)?;
        }
        Ok(values)
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    workspace.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let working_directory = option_string(&options, "working_directory")?
          .ok_or_else(|| mlua::Error::external("Workspace update requires 'working_directory'"))?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::UpdateWorkspace {
            id: resolve_command_id(&options, &snapshot, "workspace")?,
            working_directory: working_directory.into(),
            name: option_string(&options, "name")?,
          });
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    workspace.set(
      "remove",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::CloseWorkspace {
            id: resolve_command_id(&options, &snapshot, "workspace")?,
          });
        Ok(())
      })?,
    )?;
  }
  register_command(
    &lua,
    &workspace,
    &commands,
    &in_event_callback,
    "last",
    RuntimeCommand::LastWorkspace,
  )?;
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    workspace.set(
      "focus",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let id = option_id(&options, "id")?
          .ok_or_else(|| mlua::Error::external("cmd.workspace.focus requires 'id'"))?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::SelectWorkspace(id));
        Ok(())
      })?,
    )?;
  }

  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let created_callbacks = Rc::clone(&created_callbacks);
    tab.set(
      "create",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        commands.borrow_mut().push_back(RuntimeCommand::NewTab {
          workspace_id: option_id(&options, "workspace")?,
          name: option_string(&options, "name")?,
          command: option_string_array(&options, "command")?,
          focus: option_focus(&options, true)?,
          callback: created_callbacks.register_optional(option_callback(&options)?),
        });
        Ok(())
      })?,
    )?;
  }
  {
    let snapshot = Rc::clone(&snapshot);
    tab.set(
      "list",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let workspace_id = option_id(&options, "workspace")?;
        let snapshot = snapshot.borrow();
        let workspace = snapshot.session.as_ref().and_then(|session| {
          session.workspaces.iter().find(|workspace| {
            workspace_id.is_none_or(|id| id == workspace.id)
              && session.active_workspace_id == workspace.id
          })
        });
        let Some(workspace) = workspace else {
          return Err(mlua::Error::external(
            "only the active Workspace's Tabs are available in this Client snapshot",
          ));
        };
        let values = lua.create_table_with_capacity(workspace.tabs.len(), 0)?;
        for (index, tab) in workspace.tabs.iter().enumerate() {
          let value = lua.create_table()?;
          value.set("id", tab.id.to_string())?;
          if !tab.name.is_empty() {
            value.set("name", tab.name.as_str())?;
          }
          value.set("process", tab.process.as_deref())?;
          value.set("directory", tab.directory.as_deref())?;
          value.set("exit_code", tab.exit_code)?;
          value.set("program_status", match &tab.program_status {
            Some(status) => Value::Table(program_status_to_lua(lua, status)?),
            None => Value::Nil,
          })?;
          value.set("selected", workspace.active_tab_id == tab.id)?;
          values.set(index + 1, value)?;
        }
        Ok(values)
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    tab.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let id = resolve_command_id(&options, &snapshot, "tab")?;
        let name = if options.contains_key("name")? {
          Some(option_string(&options, "name")?)
        } else {
          None
        };
        let index = option_id(&options, "index")?.map(|index| index as i64);
        if name.is_none() && index.is_none() {
          return Ok(());
        }
        let mut queued = commands.borrow_mut();
        if let Some(name) = name {
          queued.push_back(RuntimeCommand::RenameTab {
            id: id.ok_or_else(|| mlua::Error::external("no active Tab to update"))?,
            name,
          });
        }
        if let Some(index) = index {
          queued.push_back(RuntimeCommand::MoveTab {
            id: id.ok_or_else(|| mlua::Error::external("no active Tab to update"))?,
            index,
          });
        }
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    tab.set(
      "remove",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        commands.borrow_mut().push_back(RuntimeCommand::CloseTab {
          id: resolve_command_id(&options, &snapshot, "tab")?,
        });
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    tab.set(
      "send",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let id = resolve_command_id(&options, &snapshot, "tab")?
          .ok_or_else(|| mlua::Error::external("no active Tab to send text to"))?;
        let text = option_string(&options, "text")?
          .ok_or_else(|| mlua::Error::external("cmd.tab.send requires 'text'"))?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::SendTab { id, text });
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    let snapshot = Rc::clone(&snapshot);
    tab.set(
      "send_key",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let id = resolve_command_id(&options, &snapshot, "tab")?
          .ok_or_else(|| mlua::Error::external("no active Tab to send keys to"))?;
        let keys = option_string_array(&options, "keys")?
          .ok_or_else(|| mlua::Error::external("cmd.tab.send_key requires 'keys'"))?;
        commands
          .borrow_mut()
          .push_back(RuntimeCommand::SendTabKey { id, keys });
        Ok(())
      })?,
    )?;
  }
  register_command(&lua, &tab, &commands, &in_event_callback, "last", RuntimeCommand::LastTab)?;
  {
    let commands = Rc::clone(&commands);
    let in_event_callback = Rc::clone(&in_event_callback);
    tab.set(
      "focus",
      lua.create_function(move |lua, values: Variadic<Value>| {
        ensure_command_context(&in_event_callback)?;
        let options = command_options(&lua, values.first())?;
        let id = option_id(&options, "id")?;
        let index = options.get::<Option<usize>>("index")?;
        let command = match (id, index) {
          (Some(id), None) => RuntimeCommand::SelectTabById(id),
          (None, Some(0)) => return Err(mlua::Error::external("tab indexes are one-based")),
          (None, Some(index)) => RuntimeCommand::SelectTab(index),
          _ => {
            return Err(mlua::Error::external("cmd.tab.focus requires exactly one of id or index"));
          }
        };
        commands.borrow_mut().push_back(command);
        Ok(())
      })?,
    )?;
  }
  lua.globals().set("cmd", cmd)?;

  let options = lua.create_table()?;
  options.set("cursor_shape", "block")?;
  options.set("set_clipboard", "on")?;
  options.set("get_clipboard", "both")?;
  options.set("live_reload", false)?;
  options.set("prefix_key", "<C-Space>")?;
  options.set("sequence_timeout_ms", 700_u64)?;
  let ui = lua.create_table()?;
  let which = lua.create_table()?;
  which.set("maxcolumns", 7_u64)?;
  which.set("maxheight", "55%")?;
  ui.set("which", which)?;
  let pty = lua.create_table()?;
  pty.set("border", "plain")?;
  ui.set("pty", pty)?;
  options.set("ui", ui)?;
  lua.globals().set("opt", options.clone())?;
  register_embedded_lua_modules(&lua)?;
  register_import_api(&lua, source_path)?;
  lua
    .load(DEFAULT_LUA_API_SOURCE)
    .set_name("@embedded/lua/defaults.lua")
    .exec()?;
  if let Some(path) = source_path {
    lua
      .load(source)
      .set_name(format!("@{}", path.display()))
      .exec()?;
  } else {
    lua.load(source).exec()?;
  }
  config_loading.set(false);

  let config_api_version = options.get::<Option<u32>>("config_version")?;
  if let Some(version) = config_api_version
    && version != CONFIG_API_VERSION
  {
    return Err(mlua::Error::external(format!(
      "config API version {version} is not supported; this program supports version {CONFIG_API_VERSION}"
    )));
  }

  let cursor_shape = options
    .get::<String>("cursor_shape")?
    .parse::<CursorShape>()
    .map_err(mlua::Error::external)?;
  let set_clipboard_value = options.get::<Option<String>>("set_clipboard")?;
  let set_clipboard = ClipboardMode::from_config(set_clipboard_value.as_deref().unwrap_or("on"))
    .map_err(mlua::Error::external)?;
  let get_clipboard_value = options.get::<Option<String>>("get_clipboard")?;
  let get_clipboard =
    GetClipboardMode::from_config(get_clipboard_value.as_deref().unwrap_or("both"))
      .map_err(mlua::Error::external)?;
  let live_reload = match options.get::<Value>("live_reload")? {
    Value::Nil => false,
    Value::Boolean(enabled) => enabled,
    _ => return Err(mlua::Error::external("opt.live_reload must be a boolean")),
  };
  let prefix_key = options
    .get::<String>("prefix_key")
    .and_then(|value| normalize_prefix_key(&value).map_err(mlua::Error::external))?;
  let default_shell = options
    .get::<Option<String>>("default_shell")?
    .map(PathBuf::from);
  let timeout_ms = options.get::<u64>("sequence_timeout_ms")?;
  let keymap = keymap.borrow().clone();
  Ok(AppConfig {
    config_api_version,
    live_reload,
    keymap,
    cursor_shape,
    set_clipboard,
    get_clipboard,
    default_shell,
    prefix_key,
    sequence_timeout: Duration::from_millis(timeout_ms),
    lua: LuaConfig {
      lua,
      options,
      globals,
      snapshot,
      subscriptions,
      commands,
      warnings,
      in_event_callback,
      reload_requested: Cell::new(false),
      ui_tree,
      pending_ui_lifecycle,
      styles,
      ui_handles,
      created_callbacks,
      _ui_leases: ui_leases,
      ui_releases: RefCell::new(ui_releases),
      launch,
      session_summaries,
      server_endpoint,
    },
  })
}

fn register_ui_api(lua: &Lua, ui: &Table, context: &UiApiContext) -> LuaResult<()> {
  let text = {
    let context = context.clone();
    lua.create_function(move |lua, options: Table| {
      ensure_ui_mutation_context(&context.config_loading, &context.in_callback)?;
      let text = options
        .get::<Option<String>>("text")?
        .ok_or_else(|| mlua::Error::external("Text nodes require a 'text' string"))?;
      let style = options
        .get::<Value>("style")
        .and_then(parse_optional_style_source)?
        .unwrap_or_default();
      let events = options.get::<Value>("events")?;
      let handle = make_text_handle(lua, &context, text, style, events)?;
      finish_ui_mutation(true, &context.config_loading, &context.commands);
      Ok(handle)
    })?
  };
  let row = create_layout_constructor(lua, context, LayoutAxis::Horizontal)?;
  let column = create_layout_constructor(lua, context, LayoutAxis::Vertical)?;
  let slices = create_slices_constructor(lua, context)?;
  let align = create_align_constructor(lua, context)?;
  let create = {
    let context = context.clone();
    lua.create_function(move |lua, options: Table| {
      ensure_ui_mutation_context(&context.config_loading, &context.in_callback)?;
      let handle = create_ui_element_handle(lua, &context, options)?;
      finish_ui_mutation(true, &context.config_loading, &context.commands);
      Ok(handle)
    })?
  };
  ui.set("text", text)?;
  ui.set("row", row)?;
  ui.set("column", column)?;
  ui.set("slices", slices)?;
  ui.set("align", align)?;
  ui.set("create", create)?;
  Ok(())
}

fn register_pre_attach_api(
  lua: &Lua,
  api: &Table,
  launch: &Table,
  commands: &Rc<RefCell<VecDeque<RuntimeCommand>>>,
  in_callback: &Rc<Cell<bool>>,
  created_callbacks: &Rc<CreatedCallbacks>,
  server_endpoint: &Rc<RefCell<Option<Endpoint>>>,
) -> LuaResult<()> {
  let session = lua.create_table()?;
  let workspace = lua.create_table()?;
  let tab = lua.create_table()?;
  api.set("session", session.clone())?;
  api.set("workspace", workspace.clone())?;
  api.set("tab", tab.clone())?;

  {
    let endpoint = Rc::clone(server_endpoint);
    session.set(
      "list",
      lua.create_function(move |lua, ()| {
        let endpoint = endpoint
          .borrow()
          .clone()
          .ok_or_else(|| mlua::Error::external("server requests require the PreAttach phase"))?;
        match crate::headless::send_request(&endpoint, HeadlessRequest::SessionList)
          .map_err(mlua::Error::external)?
        {
          HeadlessResult::Sessions(items) => summaries_to_lua(lua, &items, session_summary_to_lua),
          _ => Err(mlua::Error::external("unexpected Session list response")),
        }
      })?,
    )?;
  }
  {
    let launch = launch.clone();
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    session.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let name = option_string(&options, "name")?
          .ok_or_else(|| mlua::Error::external("cmd.pre_attach.session.update requires 'name'"))?;
        let explicit_id = option_string(&options, "id")?;
        let implicit = explicit_id.is_none();
        let session_id = match explicit_id {
          Some(id) => Some(id),
          None => Some(launch.get::<Option<String>>("session")?.ok_or_else(|| {
            mlua::Error::external("PreAttach requires a resolved Session target")
          })?),
        };
        if implicit {
          launch.set("session", name.as_str())?;
        }
        queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::SessionRename {
          id: session_id,
          name,
        })
      })?,
    )?;
  }
  {
    let launch = launch.clone();
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    session.set(
      "remove",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let explicit_id = option_string(&options, "id")?;
        let implicit = explicit_id.is_none();
        let session_id = match explicit_id {
          Some(id) => Some(id),
          None => Some(launch.get::<Option<String>>("session")?.ok_or_else(|| {
            mlua::Error::external("PreAttach requires a resolved Session target")
          })?),
        };
        if implicit {
          launch.set("session", Value::Nil)?;
        }
        queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::SessionRemove {
          id: session_id,
        })
      })?,
    )?;
  }

  {
    let endpoint = Rc::clone(server_endpoint);
    workspace.set(
      "list",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let session_id = option_string(&options, "session")?;
        let endpoint = endpoint
          .borrow()
          .clone()
          .ok_or_else(|| mlua::Error::external("server requests require the PreAttach phase"))?;
        match crate::headless::send_request(&endpoint, HeadlessRequest::WorkspaceList {
          session_id,
        })
        .map_err(mlua::Error::external)?
        {
          HeadlessResult::Workspaces(items) => {
            summaries_to_lua(lua, &items, workspace_summary_to_lua)
          }
          _ => Err(mlua::Error::external("unexpected Workspace list response")),
        }
      })?,
    )?;
  }
  {
    let launch = launch.clone();
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    let created_callbacks = Rc::clone(created_callbacks);
    workspace.set(
      "create",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let directory = option_string(&options, "working_directory")?.ok_or_else(|| {
          mlua::Error::external("Workspace creation requires 'working_directory'")
        })?;
        let session_id = match option_string(&options, "session")? {
          Some(id) => Some(id),
          None => Some(launch.get::<Option<String>>("session")?.ok_or_else(|| {
            mlua::Error::external("PreAttach requires a resolved Session target")
          })?),
        };
        queue_pre_attach_create(
          &commands,
          &in_callback,
          HeadlessRequest::WorkspaceCreate {
            session_id: session_id,
            name: option_string(&options, "name")?,
            working_directory: PathBuf::from(directory),
            focus: option_focus(&options, false)?,
          },
          created_callbacks.register_optional(option_callback(&options)?),
        )
      })?,
    )?;
  }
  {
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    workspace.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let id = option_string(&options, "id")?
          .ok_or_else(|| mlua::Error::external("cmd.pre_attach.workspace.update requires 'id'"))?;
        let name = option_string(&options, "name")?;
        let directory = option_string(&options, "working_directory")?;
        if let Some(name) = name {
          queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::WorkspaceRename {
            id: Some(id.clone()),
            name,
          })?;
        }
        if let Some(working_directory) = directory {
          queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::WorkspaceSetCwd {
            id: Some(id),
            working_directory: PathBuf::from(working_directory),
          })?;
        }
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    workspace.set(
      "remove",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let id = option_string(&options, "id")?
          .ok_or_else(|| mlua::Error::external("cmd.pre_attach.workspace.remove requires 'id'"))?;
        queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::WorkspaceRemove {
          id: Some(id),
        })
      })?,
    )?;
  }

  {
    let endpoint = Rc::clone(server_endpoint);
    tab.set(
      "list",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let workspace_id = option_string(&options, "workspace")?;
        let endpoint = endpoint
          .borrow()
          .clone()
          .ok_or_else(|| mlua::Error::external("server requests require the PreAttach phase"))?;
        match crate::headless::send_request(&endpoint, HeadlessRequest::TabList { workspace_id })
          .map_err(mlua::Error::external)?
        {
          HeadlessResult::Tabs(items) => summaries_to_lua(lua, &items, tab_summary_to_lua),
          _ => Err(mlua::Error::external("unexpected Tab list response")),
        }
      })?,
    )?;
  }
  {
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    let created_callbacks = Rc::clone(created_callbacks);
    tab.set(
      "create",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let workspace_id = option_string(&options, "workspace")?
          .ok_or_else(|| mlua::Error::external("cmd.pre_attach.tab.create requires 'workspace'"))?;
        queue_pre_attach_create(
          &commands,
          &in_callback,
          HeadlessRequest::TabCreate {
            workspace_id: Some(workspace_id),
            name: option_string(&options, "name")?,
            command: option_string_array(&options, "command")?,
            focus: option_focus(&options, false)?,
          },
          created_callbacks.register_optional(option_callback(&options)?),
        )
      })?,
    )?;
  }
  {
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    tab.set(
      "update",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let id = option_string(&options, "id")?
          .ok_or_else(|| mlua::Error::external("cmd.pre_attach.tab.update requires 'id'"))?;
        if options.contains_key("name")? {
          queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::TabRename {
            id: Some(id.clone()),
            name: option_string(&options, "name")?,
          })?;
        }
        if let Some(index) = options.get::<Option<i64>>("index")? {
          queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::TabMove {
            id: Some(id),
            index,
          })?;
        }
        Ok(())
      })?,
    )?;
  }
  {
    let commands = Rc::clone(commands);
    let in_callback = Rc::clone(in_callback);
    tab.set(
      "remove",
      lua.create_function(move |lua, values: Variadic<Value>| {
        let options = command_options(&lua, values.first())?;
        let id = option_string(&options, "id")?
          .ok_or_else(|| mlua::Error::external("cmd.pre_attach.tab.remove requires 'id'"))?;
        queue_pre_attach_request(&commands, &in_callback, HeadlessRequest::TabRemove {
          id: Some(id),
        })
      })?,
    )?;
  }
  Ok(())
}

fn queue_pre_attach_request(
  commands: &RefCell<VecDeque<RuntimeCommand>>,
  in_callback: &Cell<bool>,
  request: HeadlessRequest,
) -> LuaResult<()> {
  queue_pre_attach_create(commands, in_callback, request, None)
}

fn queue_pre_attach_create(
  commands: &RefCell<VecDeque<RuntimeCommand>>,
  in_callback: &Cell<bool>,
  request: HeadlessRequest,
  callback: Option<u64>,
) -> LuaResult<()> {
  ensure_command_context(in_callback)?;
  commands
    .borrow_mut()
    .push_back(RuntimeCommand::PreAttachServer { request, callback });
  Ok(())
}

fn register_style_api(
  lua: &Lua,
  style: &Table,
  styles: &Rc<RefCell<StyleRegistry>>,
  commands: &Rc<RefCell<VecDeque<RuntimeCommand>>>,
  config_loading: &Rc<Cell<bool>>,
  in_callback: &Rc<Cell<bool>>,
  warnings: &Rc<RefCell<Vec<String>>>,
) -> LuaResult<()> {
  style.set(
    "ref",
    lua.create_function(|lua, name: String| {
      if name.trim().is_empty() {
        return Err(mlua::Error::external("style group name must not be empty"));
      }
      lua.create_userdata(StyleGroupReference(name))
    })?,
  )?;
  {
    let styles = Rc::clone(styles);
    let commands = Rc::clone(commands);
    let config_loading = Rc::clone(config_loading);
    let in_callback = Rc::clone(in_callback);
    style.set(
      "create",
      lua.create_function(move |_, (name, value): (String, Value)| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        let definition = parse_style_definition(value)?;
        let changed = styles
          .borrow_mut()
          .create_group(name, definition)
          .map_err(mlua::Error::external)?;
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?,
    )?;
  }
  {
    let styles = Rc::clone(styles);
    let commands = Rc::clone(commands);
    let config_loading = Rc::clone(config_loading);
    let in_callback = Rc::clone(in_callback);
    let warnings = Rc::clone(warnings);
    style.set(
      "define_theme",
      lua.create_function(move |_, (name, colors, groups): (String, Table, Table)| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        let colors = parse_theme_colors(&colors)?;
        let groups = parse_theme_groups(&groups)?;
        let (changed, definition_warnings) = styles
          .borrow_mut()
          .define_theme(name, colors, groups)
          .map_err(mlua::Error::external)?;
        warnings.borrow_mut().extend(definition_warnings);
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?,
    )?;
  }
  {
    let styles = Rc::clone(styles);
    let commands = Rc::clone(commands);
    let config_loading = Rc::clone(config_loading);
    let in_callback = Rc::clone(in_callback);
    style.set(
      "apply_theme",
      lua.create_function(move |_, name: String| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        let changed = styles
          .borrow_mut()
          .apply_theme(&name)
          .map_err(mlua::Error::external)?;
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?,
    )?;
  }
  {
    let styles = Rc::clone(styles);
    style.set(
      "themes",
      lua
        .create_function(move |lua, ()| lua.create_sequence_from(styles.borrow().theme_names()))?,
    )?;
  }
  Ok(())
}

fn ensure_ui_mutation_context(
  config_loading: &Cell<bool>,
  in_callback: &Cell<bool>,
) -> LuaResult<()> {
  if config_loading.get() {
    Ok(())
  } else {
    ensure_command_context(in_callback)
  }
}

fn finish_ui_mutation(
  changed: bool,
  config_loading: &Cell<bool>,
  commands: &RefCell<VecDeque<RuntimeCommand>>,
) {
  if changed && !config_loading.get() {
    commands.borrow_mut().push_back(RuntimeCommand::Redraw);
  }
}

fn parse_optional_style_source(value: Value) -> LuaResult<Option<StyleSource>> {
  match value {
    Value::Nil => Ok(None),
    Value::UserData(value) => {
      Ok(Some(StyleSource::Group(value.borrow::<StyleGroupReference>()?.0.clone())))
    }
    Value::Table(_) => Ok(parse_style(value)?.map(StyleSource::Inline)),
    _ => Err(mlua::Error::external("style must be a style table or cmd.style.ref(group_name)")),
  }
}

fn track_ui_handle(
  lua: &Lua,
  leases: &Table,
  sender: &Sender<UiHandleRelease>,
  handle: &Table,
  kind: UiHandleKind,
  id: u64,
) -> LuaResult<()> {
  let lease = lua.create_userdata(UiHandleLease {
    release: UiHandleRelease { kind, id },
    sender: sender.clone(),
  })?;
  leases.set(handle.clone(), lease)
}

fn ui_node_id(handle: &Table) -> LuaResult<u64> {
  handle
    .get::<Option<u64>>("__zmux_ui_node")?
    .ok_or_else(|| mlua::Error::external("expected a UI node handle"))
}

fn parse_child_size(value: Value) -> LuaResult<crate::ui::ChildSize> {
  match value {
    Value::Nil => Ok(crate::ui::ChildSize::Auto),
    Value::Integer(size) if (0..=i64::from(u16::MAX)).contains(&size) => {
      Ok(crate::ui::ChildSize::Fixed(size as u16))
    }
    Value::String(value) => match value.to_string_lossy().as_str() {
      "auto" => Ok(crate::ui::ChildSize::Auto),
      "fill" => Ok(crate::ui::ChildSize::Fill),
      _ => Err(mlua::Error::external("size must be 'auto', 'fill', or a cell count")),
    },
    _ => Err(mlua::Error::external("size must be 'auto', 'fill', or a cell count")),
  }
}

fn parse_ui_children(children: &Table) -> LuaResult<Vec<UiChild>> {
  children
    .sequence_values::<Value>()
    .map(|value| {
      let value = value?;
      let Value::Table(spec) = value else {
        return Err(mlua::Error::external(
          "Layout children must be UI node handles or child specs",
        ));
      };
      if let Some(handle) = spec.get::<Option<Table>>("content")? {
        Ok(UiChild {
          node_id: ui_node_id(&handle)?,
          size: parse_child_size(spec.get::<Value>("size")?)?,
        })
      } else {
        Ok(UiChild {
          node_id: ui_node_id(&spec)?,
          size: crate::ui::ChildSize::Auto,
        })
      }
    })
    .collect()
}

fn parse_slice_items(items: &Table) -> LuaResult<Vec<UiSlice>> {
  items
    .sequence_values::<Table>()
    .map(|value| {
      let item = value?;
      let index = item
        .get::<Option<u16>>("index")?
        .filter(|index| *index > 0)
        .ok_or_else(|| mlua::Error::external("slice items require a positive 1-based 'index'"))?;
      let width = item
        .get::<Option<u16>>("width")?
        .filter(|width| *width > 0)
        .ok_or_else(|| mlua::Error::external("slice items require a positive 'width'"))?;
      let content = item
        .get::<Option<Table>>("content")?
        .ok_or_else(|| mlua::Error::external("slice items require a UI node in 'content'"))?;
      Ok(UiSlice {
        index,
        width,
        node_id: ui_node_id(&content)?,
      })
    })
    .collect()
}

fn parse_slice_count(value: Value) -> LuaResult<u16> {
  match value {
    Value::Integer(value) if (1..=i64::from(u16::MAX)).contains(&value) => Ok(value as u16),
    _ => Err(mlua::Error::external("'slices' must be a positive integer")),
  }
}

fn parse_horizontal_alignment(value: &str) -> LuaResult<HorizontalAlignment> {
  match value {
    "left" => Ok(HorizontalAlignment::Left),
    "center" => Ok(HorizontalAlignment::Center),
    "right" => Ok(HorizontalAlignment::Right),
    _ => Err(mlua::Error::external("horizontal alignment must be 'left', 'center', or 'right'")),
  }
}

#[derive(Default)]
struct ParsedUiKeys {
  bindings: HashMap<KeyStroke, Function>,
  legend_slots: Vec<Option<UiKeyLegendEntry>>,
  legend_indices: HashMap<KeyStroke, usize>,
  warnings: Vec<String>,
}

impl ParsedUiKeys {
  fn legend(&self) -> Vec<UiKeyLegendEntry> {
    self.legend_slots.iter().flatten().cloned().collect()
  }

  fn record_warnings(&mut self, warnings: &Rc<RefCell<Vec<String>>>) {
    warnings.borrow_mut().append(&mut self.warnings);
  }
}

fn parse_ui_keys(keys: &Table) -> LuaResult<ParsedUiKeys> {
  let mut entries = Vec::new();
  for entry in keys.clone().pairs::<Value, Value>() {
    let (index, value) = entry?;
    let Value::Integer(index) = index else {
      return Err(mlua::Error::external("UI key bindings must be an array of entry tables"));
    };
    if index <= 0 {
      return Err(mlua::Error::external("UI key binding entries must use positive array indices"));
    }
    let Value::Table(binding) = value else {
      return Err(mlua::Error::external("UI key binding entries must be tables"));
    };
    entries.push((index, binding));
  }
  entries.sort_by_key(|(index, _)| *index);

  let mut parsed = ParsedUiKeys::default();
  for (offset, (index, binding)) in entries.into_iter().enumerate() {
    if index != offset as i64 + 1 {
      return Err(mlua::Error::external("UI key bindings must be a dense array"));
    }
    let key = binding
      .get::<String>("key")
      .map_err(|_| mlua::Error::external("UI key binding entries require a string 'key'"))?;
    let sequence = parse_key_notation(&key).map_err(mlua::Error::external)?;
    if sequence.len() != 1 {
      return Err(mlua::Error::external(
        "focused UI bindings must be single direct keys; use the global leader map for sequences",
      ));
    }
    let callback = binding
      .get::<Function>("action")
      .map_err(|_| mlua::Error::external("UI key binding entries require a function 'action'"))?;
    let stroke = sequence[0];
    let key_label = crate::input::key_notation::key_stroke_to_string(&stroke);
    let is_duplicate = parsed.bindings.insert(stroke, callback).is_some();
    let legend_entry = binding
      .get::<Option<String>>("desc")
      .map_err(|_| mlua::Error::external("UI key binding 'desc' must be a string or nil"))?
      .map(|desc| UiKeyLegendEntry {
        key: key_label.clone(),
        desc,
      });
    match parsed.legend_indices.get(&stroke) {
      Some(&legend_index) => parsed.legend_slots[legend_index] = legend_entry,
      None => {
        let legend_index = parsed.legend_slots.len();
        parsed.legend_slots.push(legend_entry);
        parsed.legend_indices.insert(stroke, legend_index);
      }
    }
    if is_duplicate {
      tracing::warn!(
        target: "zmux::operation",
        key = %key_label,
        "duplicate UI key binding; later binding wins"
      );
      parsed
        .warnings
        .push(format!("Duplicate UI key binding '{key_label}'; later binding wins"));
    }
  }
  Ok(parsed)
}

fn ui_keymap_table(lua: &Lua, bindings: &HashMap<KeyStroke, Function>) -> LuaResult<Table> {
  let table = lua.create_table_with_capacity(bindings.len(), 0)?;
  for (key, callback) in bindings {
    table.set(crate::input::key_notation::key_stroke_to_string(key), callback.clone())?;
  }
  Ok(table)
}

fn parse_drawer_side(value: &str) -> LuaResult<DrawerSide> {
  match value {
    "left" => Ok(DrawerSide::Left),
    "right" => Ok(DrawerSide::Right),
    _ => Err(mlua::Error::external("drawer side must be 'left' or 'right'")),
  }
}

fn parse_ui_size(value: Value) -> LuaResult<UiSize> {
  match value {
    Value::Nil => Ok(UiSize::Auto),
    Value::Integer(size) if (0..=i64::from(u16::MAX)).contains(&size) => {
      Ok(UiSize::Fixed(size as u16))
    }
    Value::String(size) if size.to_string_lossy() == "auto" => Ok(UiSize::Auto),
    _ => Err(mlua::Error::external("UI size must be 'auto' or a non-negative cell count")),
  }
}

fn parse_ui_coordinate(value: Value, property: &str) -> LuaResult<u16> {
  match value {
    Value::Nil => Ok(0),
    Value::Integer(value) if (0..=i64::from(u16::MAX)).contains(&value) => Ok(value as u16),
    _ => Err(mlua::Error::external(format!(
      "UI coordinate '{property}' must be a non-negative cell count"
    ))),
  }
}

fn parse_toast_position(value: &str) -> LuaResult<ToastPosition> {
  match value {
    "top_right" => Ok(ToastPosition::TopRight),
    "top_center" => Ok(ToastPosition::TopCenter),
    "bottom_right" => Ok(ToastPosition::BottomRight),
    "bottom_center" => Ok(ToastPosition::BottomCenter),
    _ => Err(mlua::Error::external(
      "Toast position must be 'top_right', 'top_center', 'bottom_right', or 'bottom_center'",
    )),
  }
}

fn parse_drawer_border(value: Value) -> LuaResult<DrawerBorder> {
  let Value::String(value) = value else {
    return Err(mlua::Error::external("UI border must be a Ratatui border preset"));
  };
  match value.to_string_lossy().as_str() {
    "none" => Ok(DrawerBorder::None),
    "plain" => Ok(DrawerBorder::Plain),
    "rounded" => Ok(DrawerBorder::Rounded),
    "double" => Ok(DrawerBorder::Double),
    "thick" => Ok(DrawerBorder::Thick),
    "light_double_dashed" => Ok(DrawerBorder::LightDoubleDashed),
    "heavy_double_dashed" => Ok(DrawerBorder::HeavyDoubleDashed),
    "light_triple_dashed" => Ok(DrawerBorder::LightTripleDashed),
    "heavy_triple_dashed" => Ok(DrawerBorder::HeavyTripleDashed),
    "light_quadruple_dashed" => Ok(DrawerBorder::LightQuadrupleDashed),
    "heavy_quadruple_dashed" => Ok(DrawerBorder::HeavyQuadrupleDashed),
    "quadrant_inside" => Ok(DrawerBorder::QuadrantInside),
    "quadrant_outside" => Ok(DrawerBorder::QuadrantOutside),
    value => Err(mlua::Error::external(format!("unknown UI border preset '{value}'"))),
  }
}

const UI_NODE_EVENTS_FORMAT: &str =
  "UI node 'events' must be a list of { names, callback, options? } tuples";

/// Parses a UI node's `events` list. Each entry is `{ names, callback, options? }`.
fn parse_ui_node_events(value: Value, snapshot: &AppSnapshot) -> LuaResult<Vec<EventRegistration>> {
  let events = match value {
    Value::Nil => return Ok(Vec::new()),
    Value::Table(events) => events,
    _ => return Err(mlua::Error::external(UI_NODE_EVENTS_FORMAT)),
  };
  let mut entries = events
    .pairs::<i64, Value>()
    .collect::<LuaResult<Vec<_>>>()
    .map_err(|_| mlua::Error::external(UI_NODE_EVENTS_FORMAT))?;
  // Keep the list order so subscriptions are dispatched in the order written.
  entries.sort_by_key(|(index, _)| *index);
  let mut registrations = Vec::new();
  for (_, value) in entries {
    let Value::Table(tuple) = value else {
      return Err(mlua::Error::external(UI_NODE_EVENTS_FORMAT));
    };
    let Value::Function(callback) = tuple.get::<Value>(2)? else {
      return Err(mlua::Error::external("UI node event callbacks must be functions"));
    };
    let options = tuple.get::<Option<Table>>(3)?;
    registrations.push(parse_event_registration(
      tuple.get::<Value>(1)?,
      callback,
      options,
      snapshot,
      false,
    )?);
  }
  Ok(registrations)
}

/// Creates the `destroy` function for a UI node, which removes it from its parent.
fn create_node_destroy(lua: &Lua, context: &UiApiContext, id: u64) -> LuaResult<Function> {
  let tree = Rc::clone(&context.tree);
  let commands = Rc::clone(&context.commands);
  let config_loading = Rc::clone(&context.config_loading);
  let in_callback = Rc::clone(&context.in_callback);
  lua.create_function(move |_, ()| {
    ensure_ui_mutation_context(&config_loading, &in_callback)?;
    let changed = tree
      .borrow_mut()
      .destroy_node(id)
      .map_err(mlua::Error::external)?;
    finish_ui_mutation(changed, &config_loading, &commands);
    Ok(())
  })
}

/// Lets `set("on_mouse", callback)` store the callback on a node handle.
///
/// Also makes the node reachable by id so hit-testing can find its handle.
fn install_node_mouse_callback(
  lua: &Lua,
  context: &UiApiContext,
  id: u64,
  handle: &Table,
) -> LuaResult<()> {
  context.handles.set(id, handle.clone())?;
  let set: Function = handle.get("set")?;
  let handles = context.handles.clone();
  let wrapped = lua.create_function(move |_, (property, value): (String, Value)| {
    if property != "on_mouse" {
      return set.call::<()>((property, value));
    }
    let callback = match value {
      Value::Nil => None,
      Value::Function(callback) => Some(callback),
      _ => return Err(mlua::Error::external("UI callback must be a function or nil")),
    };
    let handle = handles
      .get::<Option<Table>>(id)?
      .ok_or_else(|| mlua::Error::external("UI node handle is no longer reachable"))?;
    handle.set("__zmux_ui_on_mouse", callback)?;
    Ok(())
  })?;
  handle.set("set", wrapped)?;
  Ok(())
}

/// Adds `destroy` to a node's handle and registers its `events` subscriptions.
fn register_ui_node_events(
  lua: &Lua,
  context: &UiApiContext,
  id: u64,
  handle: &Table,
  set: &Function,
  events: Value,
) -> LuaResult<()> {
  install_node_mouse_callback(lua, context, id, handle)?;
  let destroy = create_node_destroy(lua, context, id)?;
  handle.set("destroy", destroy.clone())?;
  let registrations = parse_ui_node_events(events, &context.snapshot.borrow())?;
  let mut subscriptions = context.subscriptions.borrow_mut();
  for registration in registrations {
    insert_registration(&mut subscriptions, registration, SubscriptionOwner::UiNode {
      id,
      functions: UiNodeFunctions {
        set: set.clone(),
        destroy: destroy.clone(),
      },
    });
  }
  Ok(())
}

fn make_text_handle(
  lua: &Lua,
  context: &UiApiContext,
  text: String,
  style: StyleSource,
  events: Value,
) -> LuaResult<Table> {
  let id = context
    .tree
    .borrow_mut()
    .create_text(text, style)
    .map_err(mlua::Error::external)?;
  let handle = lua.create_table()?;
  handle.set("__zmux_ui_node", id)?;
  let set = {
    let tree = Rc::clone(&context.tree);
    let commands = Rc::clone(&context.commands);
    let config_loading = Rc::clone(&context.config_loading);
    let in_callback = Rc::clone(&context.in_callback);
    lua.create_function(move |_, (property, value): (String, Value)| {
      ensure_ui_mutation_context(&config_loading, &in_callback)?;
      let changed = match property.as_str() {
        "text" => {
          let Value::String(value) = value else {
            return Err(mlua::Error::external("Text 'text' property must be a string"));
          };
          tree
            .borrow_mut()
            .set_text(id, value.to_string_lossy())
            .map_err(mlua::Error::external)?
        }
        "style" => {
          let style = parse_optional_style_source(value)?.unwrap_or_default();
          tree
            .borrow_mut()
            .set_text_style(id, style)
            .map_err(mlua::Error::external)?
        }
        _ => return Err(mlua::Error::external(format!("unknown Text property '{property}'"))),
      };
      finish_ui_mutation(changed, &config_loading, &commands);
      Ok(())
    })?
  };
  handle.set("set", set.clone())?;
  register_ui_node_events(lua, context, id, &handle, &set, events)?;
  track_ui_handle(lua, &context.leases, &context.release_sender, &handle, UiHandleKind::Node, id)?;
  Ok(handle)
}

fn create_layout_constructor(
  lua: &Lua,
  context: &UiApiContext,
  axis: LayoutAxis,
) -> LuaResult<Function> {
  let context = context.clone();
  lua.create_function(move |lua, (children, options): (Table, Option<Table>)| {
    ensure_ui_mutation_context(&context.config_loading, &context.in_callback)?;
    let children = parse_ui_children(&children)?;
    let events = options
      .map(|options| options.get::<Value>("events"))
      .transpose()?
      .unwrap_or(Value::Nil);
    let id = context
      .tree
      .borrow_mut()
      .create_layout(axis, children)
      .map_err(mlua::Error::external)?;
    let handle = lua.create_table()?;
    handle.set("__zmux_ui_node", id)?;
    let set = {
      let tree = Rc::clone(&context.tree);
      let commands = Rc::clone(&context.commands);
      let config_loading = Rc::clone(&context.config_loading);
      let in_callback = Rc::clone(&context.in_callback);
      lua.create_function(move |_, (property, value): (String, Value)| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        if property != "children" {
          return Err(mlua::Error::external(format!("unknown Layout property '{property}'")));
        }
        let Value::Table(children) = value else {
          return Err(mlua::Error::external("Layout 'children' property must be an array"));
        };
        let children = parse_ui_children(&children)?;
        let changed = tree
          .borrow_mut()
          .set_children(id, children)
          .map_err(mlua::Error::external)?;
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?
    };
    handle.set("set", set.clone())?;
    register_ui_node_events(lua, &context, id, &handle, &set, events)?;
    track_ui_handle(
      lua,
      &context.leases,
      &context.release_sender,
      &handle,
      UiHandleKind::Node,
      id,
    )?;
    finish_ui_mutation(true, &context.config_loading, &context.commands);
    Ok(handle)
  })
}

fn create_slices_constructor(lua: &Lua, context: &UiApiContext) -> LuaResult<Function> {
  let context = context.clone();
  lua.create_function(move |lua, options: Table| {
    ensure_ui_mutation_context(&context.config_loading, &context.in_callback)?;
    let slices = parse_slice_count(options.get::<Value>("slices")?)?;
    let items = options
      .get::<Option<Table>>("items")?
      .ok_or_else(|| mlua::Error::external("Slices nodes require an 'items' array"))?;
    let items = parse_slice_items(&items)?;
    let events = options.get::<Value>("events")?;
    let id = context
      .tree
      .borrow_mut()
      .create_slices(slices, items)
      .map_err(mlua::Error::external)?;
    let handle = lua.create_table()?;
    handle.set("__zmux_ui_node", id)?;
    let set = {
      let tree = Rc::clone(&context.tree);
      let commands = Rc::clone(&context.commands);
      let config_loading = Rc::clone(&context.config_loading);
      let in_callback = Rc::clone(&context.in_callback);
      lua.create_function(move |_, (property, value): (String, Value)| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        let changed = match property.as_str() {
          "slices" => tree
            .borrow_mut()
            .set_slice_count(id, parse_slice_count(value)?)
            .map_err(mlua::Error::external)?,
          "items" => {
            let Value::Table(items) = value else {
              return Err(mlua::Error::external("Slices 'items' property must be an array"));
            };
            tree
              .borrow_mut()
              .set_slice_items(id, parse_slice_items(&items)?)
              .map_err(mlua::Error::external)?
          }
          _ => return Err(mlua::Error::external(format!("unknown Slices property '{property}'"))),
        };
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?
    };
    handle.set("set", set.clone())?;
    register_ui_node_events(lua, &context, id, &handle, &set, events)?;
    track_ui_handle(
      lua,
      &context.leases,
      &context.release_sender,
      &handle,
      UiHandleKind::Node,
      id,
    )?;
    finish_ui_mutation(true, &context.config_loading, &context.commands);
    Ok(handle)
  })
}

fn create_align_constructor(lua: &Lua, context: &UiApiContext) -> LuaResult<Function> {
  let context = context.clone();
  lua.create_function(move |lua, options: Table| {
    ensure_ui_mutation_context(&context.config_loading, &context.in_callback)?;
    let child = options
      .get::<Option<Table>>("content")?
      .ok_or_else(|| mlua::Error::external("Align nodes require a 'content' UI node"))?;
    let horizontal = parse_horizontal_alignment(
      &options
        .get::<Option<String>>("horizontal")?
        .unwrap_or_else(|| "left".to_owned()),
    )?;
    let style = options
      .get::<Value>("style")
      .and_then(parse_optional_style_source)?
      .unwrap_or_default();
    let fill_width = options.get::<Option<bool>>("fill")?.unwrap_or(false);
    let events = options.get::<Value>("events")?;
    let id = context
      .tree
      .borrow_mut()
      .create_align(ui_node_id(&child)?, horizontal, style, fill_width)
      .map_err(mlua::Error::external)?;
    let handle = lua.create_table()?;
    handle.set("__zmux_ui_node", id)?;
    let set = {
      let tree = Rc::clone(&context.tree);
      let commands = Rc::clone(&context.commands);
      let config_loading = Rc::clone(&context.config_loading);
      let in_callback = Rc::clone(&context.in_callback);
      lua.create_function(move |_, (property, value): (String, Value)| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        let changed = match property.as_str() {
          "content" => {
            let Value::Table(child) = value else {
              return Err(mlua::Error::external("Align 'content' property must be a UI node"));
            };
            tree
              .borrow_mut()
              .set_alignment_child(id, ui_node_id(&child)?)
              .map_err(mlua::Error::external)?
          }
          "horizontal" => {
            let Value::String(horizontal) = value else {
              return Err(mlua::Error::external("Align 'horizontal' property must be a string"));
            };
            tree
              .borrow_mut()
              .set_alignment(id, parse_horizontal_alignment(&horizontal.to_string_lossy())?)
              .map_err(mlua::Error::external)?
          }
          "style" => tree
            .borrow_mut()
            .set_alignment_style(id, parse_optional_style_source(value)?.unwrap_or_default())
            .map_err(mlua::Error::external)?,
          "fill" => {
            let Value::Boolean(fill_width) = value else {
              return Err(mlua::Error::external("Align 'fill' property must be a boolean"));
            };
            tree
              .borrow_mut()
              .set_alignment_fill_width(id, fill_width)
              .map_err(mlua::Error::external)?
          }
          _ => return Err(mlua::Error::external(format!("unknown Align property '{property}'"))),
        };
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?
    };
    handle.set("set", set.clone())?;
    register_ui_node_events(lua, &context, id, &handle, &set, events)?;
    track_ui_handle(
      lua,
      &context.leases,
      &context.release_sender,
      &handle,
      UiHandleKind::Node,
      id,
    )?;
    finish_ui_mutation(true, &context.config_loading, &context.commands);
    Ok(handle)
  })
}

fn create_ui_element_handle(lua: &Lua, context: &UiApiContext, options: Table) -> LuaResult<Table> {
  let type_name = options
    .get::<Option<String>>("type")?
    .unwrap_or_else(|| "drawer".to_owned());
  let element_type = match type_name.as_str() {
    "bar" => UiElementType::Bar {
      position: match options
        .get::<Option<String>>("position")?
        .as_deref()
        .unwrap_or("top")
      {
        "top" => BarPosition::Top,
        "bottom" => BarPosition::Bottom,
        _ => return Err(mlua::Error::external("Bar position must be 'top' or 'bottom'")),
      },
    },
    "drawer" => UiElementType::Drawer {
      side: parse_drawer_side(
        &options
          .get::<Option<String>>("side")?
          .unwrap_or_else(|| "left".to_owned()),
      )?,
      width: parse_ui_size(options.get::<Value>("width")?)?,
    },
    "modal" => UiElementType::Modal {
      width: parse_ui_size(options.get::<Value>("width")?)?,
      height: parse_ui_size(options.get::<Value>("height")?)?,
    },
    "popover" => UiElementType::Popover {
      x: parse_ui_coordinate(options.get::<Value>("x")?, "x")?,
      y: parse_ui_coordinate(options.get::<Value>("y")?, "y")?,
      width: parse_ui_size(options.get::<Value>("width")?)?,
      height: parse_ui_size(options.get::<Value>("height")?)?,
    },
    "bottom_panel" => UiElementType::BottomPanel {
      height: parse_ui_size(options.get::<Value>("height")?)?,
    },
    "toast" => {
      let position = parse_toast_position(
        &options
          .get::<Option<String>>("position")?
          .unwrap_or_else(|| "top_right".to_owned()),
      )?;
      let duration = Duration::from_millis(options.get::<Option<u64>>("duration")?.unwrap_or(3000));
      UiElementType::Toast { position, duration }
    }
    _ => {
      return Err(mlua::Error::external(
        "cmd.ui.create type must be 'bar', 'drawer', 'modal', 'popover', 'bottom_panel', or 'toast'",
      ));
    }
  };
  let title = options.get::<Option<String>>("title")?.unwrap_or_default();
  let is_toast = matches!(element_type, UiElementType::Toast { .. });
  let border = match options.get::<Value>("border")? {
    Value::Nil if is_toast => DrawerBorder::QuadrantOutside,
    Value::Nil => DrawerBorder::Plain,
    value => parse_drawer_border(value)?,
  };
  let border_style = options
    .get::<Value>("border_style")
    .and_then(parse_optional_style_source)?
    .unwrap_or_else(|| {
      if is_toast {
        StyleSource::Group("Toast.Border".to_owned())
      } else {
        StyleSource::default()
      }
    });
  let style = options
    .get::<Value>("style")
    .and_then(parse_optional_style_source)?
    .unwrap_or_else(|| {
      if is_toast {
        StyleSource::Group("Toast.Background".to_owned())
      } else {
        StyleSource::default()
      }
    });
  let content = options
    .get::<Option<Table>>("content")?
    .ok_or_else(|| mlua::Error::external("UI elements require a 'content' UI node"))?;
  let content_id = ui_node_id(&content)?;
  let mut keys = options
    .get::<Option<Table>>("keys")?
    .map(|keys| parse_ui_keys(&keys))
    .transpose()?
    .unwrap_or_default();
  keys.record_warnings(&context.warnings);
  let key_legend = keys.legend();
  let on_key = options.get::<Option<Function>>("on_key")?;
  let on_paste = options.get::<Option<Function>>("on_paste")?;
  let on_focus = options.get::<Option<Function>>("on_focus")?;
  let on_blur = options.get::<Option<Function>>("on_blur")?;
  let on_show = options.get::<Option<Function>>("on_show")?;
  let on_hide = options.get::<Option<Function>>("on_hide")?;
  let on_mouse = options.get::<Option<Function>>("on_mouse")?;
  let is_non_focusable =
    matches!(element_type, UiElementType::Toast { .. } | UiElementType::Bar { .. });
  if is_non_focusable && (!keys.bindings.is_empty() || on_key.is_some() || on_paste.is_some()) {
    return Err(mlua::Error::external("Bar and Toast elements do not support input callbacks"));
  }
  if is_non_focusable && (on_focus.is_some() || on_blur.is_some()) {
    return Err(mlua::Error::external("Bar and Toast elements do not support focus callbacks"));
  }
  let id = Rc::new(Cell::new(0_u64));
  let handle = make_ui_element_handle(lua, context, Rc::clone(&id), is_non_focusable)?;
  let before = capture_ui_lifecycle_state(&context.tree);
  let element_id = context
    .tree
    .borrow_mut()
    .create_element(UiElementOptions {
      element_type,
      title,
      border,
      border_style,
      style,
      content_id,
      key_legend,
      visible: options.get::<Option<bool>>("visible")?.unwrap_or(false),
    })
    .map_err(mlua::Error::external)?;
  id.set(element_id);
  handle.set("__zmux_ui_element", element_id)?;
  handle.set("__zmux_ui_keys", ui_keymap_table(lua, &keys.bindings)?)?;
  handle.set("__zmux_ui_on_key", on_key)?;
  handle.set("__zmux_ui_on_paste", on_paste)?;
  handle.set("__zmux_ui_on_focus", on_focus)?;
  handle.set("__zmux_ui_on_blur", on_blur)?;
  handle.set("__zmux_ui_on_show", on_show)?;
  handle.set("__zmux_ui_on_hide", on_hide)?;
  handle.set("__zmux_ui_on_mouse", on_mouse)?;
  context.handles.set(element_id, handle.clone())?;
  track_ui_handle(
    lua,
    &context.leases,
    &context.release_sender,
    &handle,
    UiHandleKind::Element,
    element_id,
  )?;
  let after = capture_ui_lifecycle_state(&context.tree);
  record_ui_lifecycle_changes(&context.pending_ui_lifecycle, before, after);
  Ok(handle)
}

fn make_ui_element_handle(
  lua: &Lua,
  context: &UiApiContext,
  id: Rc<Cell<u64>>,
  is_non_focusable: bool,
) -> LuaResult<Table> {
  let handle = lua.create_table()?;
  let set = {
    let tree = Rc::clone(&context.tree);
    let handles = context.handles.clone();
    let id_for_keys = Rc::clone(&id);
    let pending_ui_lifecycle = Rc::clone(&context.pending_ui_lifecycle);
    let commands = Rc::clone(&context.commands);
    let warnings = Rc::clone(&context.warnings);
    let config_loading = Rc::clone(&context.config_loading);
    let in_callback = Rc::clone(&context.in_callback);
    let id = Rc::clone(&id);
    lua.create_function(move |lua, (property, value): (String, Value)| {
      ensure_ui_mutation_context(&config_loading, &in_callback)?;
      if property == "keys" {
        if is_non_focusable {
          return Err(mlua::Error::external("Bar and Toast elements do not support key bindings"));
        }
        let Value::Table(keys) = value else {
          return Err(mlua::Error::external("UI element 'keys' property must be a table"));
        };
        let mut keys = parse_ui_keys(&keys)?;
        keys.record_warnings(&warnings);
        let handle = handles
          .get::<Option<Table>>(id_for_keys.get())?
          .ok_or_else(|| mlua::Error::external("UI element handle is no longer reachable"))?;
        let changed = tree
          .borrow_mut()
          .set_element_key_legend(id_for_keys.get(), keys.legend())
          .map_err(mlua::Error::external)?;
        handle.set("__zmux_ui_keys", ui_keymap_table(lua, &keys.bindings)?)?;
        finish_ui_mutation(changed, &config_loading, &commands);
        return Ok(());
      }
      if matches!(
        property.as_str(),
        "on_key" | "on_paste" | "on_focus" | "on_blur" | "on_show" | "on_hide" | "on_mouse"
      ) {
        if is_non_focusable && matches!(property.as_str(), "on_key" | "on_paste") {
          return Err(mlua::Error::external(
            "Bar and Toast elements do not support input callbacks",
          ));
        }
        if is_non_focusable && matches!(property.as_str(), "on_focus" | "on_blur") {
          return Err(mlua::Error::external(
            "Bar and Toast elements do not support focus callbacks",
          ));
        }
        let callback = match value {
          Value::Nil => None,
          Value::Function(callback) => Some(callback),
          _ => return Err(mlua::Error::external("UI callback must be a function or nil")),
        };
        let field = match property.as_str() {
          "on_key" => "__zmux_ui_on_key",
          "on_paste" => "__zmux_ui_on_paste",
          "on_focus" => "__zmux_ui_on_focus",
          "on_blur" => "__zmux_ui_on_blur",
          "on_show" => "__zmux_ui_on_show",
          "on_hide" => "__zmux_ui_on_hide",
          "on_mouse" => "__zmux_ui_on_mouse",
          _ => unreachable!(),
        };
        let handle = handles
          .get::<Option<Table>>(id_for_keys.get())?
          .ok_or_else(|| mlua::Error::external("UI element handle is no longer reachable"))?;
        handle.set(field, callback)?;
        return Ok(());
      }
      if property == "content" {
        let Value::Table(content) = value else {
          return Err(mlua::Error::external("Bar 'content' property must be a UI node"));
        };
        let changed = tree
          .borrow_mut()
          .replace_element_content(id.get(), ui_node_id(&content)?)
          .map_err(mlua::Error::external)?;
        finish_ui_mutation(changed, &config_loading, &commands);
        return Ok(());
      }
      if property == "visible" {
        let Value::Boolean(visible) = value else {
          return Err(mlua::Error::external("UI element 'visible' property must be a boolean"));
        };
        let before = capture_ui_lifecycle_state(&tree);
        let changed = if visible {
          tree.borrow_mut().show(id.get())
        } else {
          tree.borrow_mut().hide(id.get())
        }
        .map_err(mlua::Error::external)?;
        let after = capture_ui_lifecycle_state(&tree);
        record_ui_lifecycle_changes(&pending_ui_lifecycle, before, after);
        finish_ui_mutation(changed, &config_loading, &commands);
        return Ok(());
      }
      let (property_kind, value) = match property.as_str() {
        "side" => {
          let Value::String(value) = value else {
            return Err(mlua::Error::external("UI element 'side' property must be a string"));
          };
          (
            UiElementProperty::Side,
            UiElementValue::Side(parse_drawer_side(&value.to_string_lossy())?),
          )
        }
        "width" => (UiElementProperty::Width, UiElementValue::Size(parse_ui_size(value)?)),
        "height" => (UiElementProperty::Height, UiElementValue::Size(parse_ui_size(value)?)),
        "x" => (UiElementProperty::X, UiElementValue::Coordinate(parse_ui_coordinate(value, "x")?)),
        "y" => (UiElementProperty::Y, UiElementValue::Coordinate(parse_ui_coordinate(value, "y")?)),
        "position" => {
          let Value::String(value) = value else {
            return Err(mlua::Error::external("Toast 'position' property must be a string"));
          };
          (
            UiElementProperty::Position,
            UiElementValue::Position(parse_toast_position(&value.to_string_lossy())?),
          )
        }
        "duration" => {
          let Value::Integer(value) = value else {
            return Err(mlua::Error::external(
              "Toast 'duration' property must be an integer number of milliseconds",
            ));
          };
          if value < 0 {
            return Err(mlua::Error::external("Toast 'duration' must not be negative"));
          }
          (
            UiElementProperty::Duration,
            UiElementValue::Duration(Duration::from_millis(value as u64)),
          )
        }
        "title" => {
          let Value::String(value) = value else {
            return Err(mlua::Error::external("UI element 'title' property must be a string"));
          };
          (UiElementProperty::Title, UiElementValue::Title(value.to_string_lossy()))
        }
        "border" => {
          (UiElementProperty::Border, UiElementValue::Border(parse_drawer_border(value)?))
        }
        "border_style" => {
          let style = parse_optional_style_source(value)?.unwrap_or_default();
          (UiElementProperty::BorderStyle, UiElementValue::Style(style))
        }
        "style" => {
          let style = parse_optional_style_source(value)?.unwrap_or_default();
          (UiElementProperty::Style, UiElementValue::Style(style))
        }
        _ => {
          return Err(mlua::Error::external(format!("unknown UI element property '{property}'")));
        }
      };
      let changed = tree
        .borrow_mut()
        .set_element_property(id.get(), property_kind, value)
        .map_err(mlua::Error::external)?;
      finish_ui_mutation(changed, &config_loading, &commands);
      Ok(())
    })?
  };
  handle.set("set", set)?;
  for action in ["show", "hide", "toggle", "focus", "blur"] {
    let tree = Rc::clone(&context.tree);
    let commands = Rc::clone(&context.commands);
    let pending_ui_lifecycle = Rc::clone(&context.pending_ui_lifecycle);
    let config_loading = Rc::clone(&context.config_loading);
    let in_callback = Rc::clone(&context.in_callback);
    let id = Rc::clone(&id);
    let action_name = action;
    handle.set(
      action,
      lua.create_function(move |_, ()| {
        ensure_ui_mutation_context(&config_loading, &in_callback)?;
        let before = capture_ui_lifecycle_state(&tree);
        let changed = match action_name {
          "show" => tree.borrow_mut().show(id.get()),
          "hide" => tree.borrow_mut().hide(id.get()),
          "toggle" => tree.borrow_mut().toggle(id.get()),
          "focus" => tree.borrow_mut().focus(id.get()),
          "blur" => tree.borrow_mut().blur(id.get()),
          _ => unreachable!(),
        }
        .map_err(mlua::Error::external)?;
        let after = capture_ui_lifecycle_state(&tree);
        record_ui_lifecycle_changes(&pending_ui_lifecycle, before, after);
        finish_ui_mutation(changed, &config_loading, &commands);
        Ok(())
      })?,
    )?;
  }
  Ok(handle)
}

fn canonical_event_name(name: &str) -> Option<&'static str> {
  Some(match name {
    "PreAttach" => "PreAttach",
    "ClientLoaded" => "ClientLoaded",
    "ConfigLoaded" => "ConfigLoaded",
    "SessionCreated" => "SessionCreated",
    "SessionChanged" => "SessionChanged",
    "SessionClosed" => "SessionClosed",
    "LastErrorChanged" => "LastErrorChanged",
    "WorkspaceCreated" => "WorkspaceCreated",
    "WorkspaceClosed" => "WorkspaceClosed",
    "WorkspaceChanged" => "WorkspaceChanged",
    "WorkspaceRenamed" => "WorkspaceRenamed",
    "WorkspaceDirectoryChanged" => "WorkspaceDirectoryChanged",
    "TabCreated" => "TabCreated",
    "TabClosed" => "TabClosed",
    "TabSelected" => "TabSelected",
    "LeaderModeChanged" => "LeaderModeChanged",
    "TerminalInfoChanged" => "TerminalInfoChanged",
    "TabProgramStatusChanged" => "TabProgramStatusChanged",
    "TabRenamed" => "TabRenamed",
    "TabIndexChanged" => "TabIndexChanged",
    "SessionRenamed" => "SessionRenamed",
    "ProcessExited" => "ProcessExited",
    "TerminalResized" => "TerminalResized",
    _ => return None,
  })
}

const SESSION_SCOPE: u8 = 1 << 0;
const WORKSPACE_SCOPE: u8 = 1 << 1;
const TAB_SCOPE: u8 = 1 << 2;

/// Returns which scope components an event can be narrowed by.
///
/// Creation events cannot be scoped by the object they create, because the
/// configuration cannot know that object's identifier yet.
fn event_scope_mask(name: &str) -> u8 {
  match name {
    "SessionChanged" | "SessionClosed" | "WorkspaceCreated" => SESSION_SCOPE,
    "WorkspaceChanged"
    | "WorkspaceClosed"
    | "TabCreated"
    | "WorkspaceRenamed"
    | "WorkspaceDirectoryChanged" => SESSION_SCOPE | WORKSPACE_SCOPE,
    "TabSelected"
    | "TabClosed"
    | "TabRenamed"
    | "TabIndexChanged"
    | "TerminalInfoChanged"
    | "TabProgramStatusChanged"
    | "ProcessExited" => SESSION_SCOPE | WORKSPACE_SCOPE | TAB_SCOPE,
    "SessionRenamed" => SESSION_SCOPE,
    _ => 0,
  }
}

/// Parses an event name or an array of event names into canonical names.
fn parse_event_names(value: Value) -> LuaResult<Vec<&'static str>> {
  let names = match value {
    Value::String(name) => vec![name.to_string_lossy()],
    Value::Table(names) => names
      .sequence_values::<Value>()
      .map(|name| match name? {
        Value::String(name) => Ok(name.to_string_lossy()),
        _ => Err(mlua::Error::external("event names must be strings")),
      })
      .collect::<LuaResult<Vec<_>>>()?,
    other => {
      return Err(mlua::Error::external(format!(
        "event names must be a string or an array of strings, got {}",
        other.type_name()
      )));
    }
  };
  if names.is_empty() {
    return Err(mlua::Error::external("at least one event name is required"));
  }
  let mut canonical = Vec::new();
  for name in names {
    let event = canonical_event_name(&name)
      .ok_or_else(|| mlua::Error::external(format!("unknown event: {name}")))?;
    if !canonical.contains(&event) {
      canonical.push(event);
    }
  }
  Ok(canonical)
}

/// Parses a runtime identifier that Lua passed back as a decimal string.
fn parse_runtime_id(id: &str) -> LuaResult<u64> {
  id.parse()
    .map_err(|_| mlua::Error::external(format!("'{id}' is not a valid identifier")))
}

/// Reads an optional event scope identifier, which Lua passes as a decimal string.
fn optional_scope_id(options: &Table, key: &str, invalid: &str) -> LuaResult<Option<u64>> {
  options
    .get::<Option<String>>(key)?
    .map(|id| id.parse().map_err(|_| mlua::Error::external(invalid)))
    .transpose()
}

/// Parses a subscription's options table into its `await` flag and scope.
///
/// `await` is only accepted when `allow_await` is set; UI node callbacks never
/// await completion.
fn parse_event_options(options: Option<Table>, allow_await: bool) -> LuaResult<(bool, EventScope)> {
  let Some(options) = options else {
    return Ok((false, EventScope::default()));
  };
  for pair in options.pairs::<Value, Value>() {
    let (key, _) = pair?;
    let Value::String(key) = key else {
      return Err(mlua::Error::external("event option names must be strings"));
    };
    match key.to_string_lossy().as_str() {
      "await" if allow_await => {}
      "await" => {
        return Err(mlua::Error::external("await is not supported for UI node events"));
      }
      "session" | "workspace" | "tab" => {}
      other => {
        return Err(mlua::Error::external(format!("unknown event option: {other}")));
      }
    }
  }
  let await_completion = options.get::<Option<bool>>("await")?.unwrap_or(false);
  let scope = EventScope {
    session: optional_scope_id(
      &options,
      "session",
      "event option 'session' must be a Session id from g.session.id, not a name",
    )?,
    workspace: optional_scope_id(
      &options,
      "workspace",
      "event option 'workspace' must be a Workspace id",
    )?,
    tab: optional_scope_id(&options, "tab", "event option 'tab' must be a Tab id")?,
  };
  Ok((await_completion, scope))
}

/// Rejects scope components that an event does not carry.
fn validate_event_scope(names: &[&'static str], scope: &EventScope) -> LuaResult<()> {
  let requested = [
    (scope.session.is_some(), SESSION_SCOPE, "session"),
    (scope.workspace.is_some(), WORKSPACE_SCOPE, "workspace"),
    (scope.tab.is_some(), TAB_SCOPE, "tab"),
  ];
  for name in names {
    let allowed = event_scope_mask(name);
    for (is_requested, bit, component) in requested {
      if is_requested && allowed & bit == 0 {
        return Err(mlua::Error::external(format!(
          "event '{name}' cannot be scoped by {component}"
        )));
      }
    }
  }
  Ok(())
}

/// Checks that every component of `scope` names an object in `snapshot`.
fn check_scope_exists(scope: &EventScope, snapshot: &AppSnapshot) -> Result<(), String> {
  let workspaces = snapshot
    .session
    .iter()
    .flat_map(|session| session.workspaces.iter());
  if let Some(session) = scope.session
    && snapshot
      .session
      .as_ref()
      .is_none_or(|current| current.id != session)
  {
    return Err(format!("no Session with id {session} exists"));
  }
  if let Some(workspace) = scope.workspace
    && !workspaces
      .clone()
      .any(|candidate| candidate.id == workspace)
  {
    return Err(format!("no Workspace with id {workspace} exists"));
  }
  if let Some(tab) = scope.tab
    && !workspaces
      .flat_map(|workspace| workspace.tabs.iter())
      .any(|candidate| candidate.id == tab)
  {
    return Err(format!("no Tab with id {tab} exists"));
  }
  Ok(())
}

/// A validated event subscription that has not been stored yet.
struct EventRegistration {
  names: Vec<&'static str>,
  scope: EventScope,
  await_completion: bool,
  function: Function,
}

fn parse_event_registration(
  names: Value,
  function: Function,
  options: Option<Table>,
  snapshot: &AppSnapshot,
  allow_await: bool,
) -> LuaResult<EventRegistration> {
  let names = parse_event_names(names)?;
  let (await_completion, scope) = parse_event_options(options, allow_await)?;
  validate_event_scope(&names, &scope)?;
  check_scope_exists(&scope, snapshot).map_err(mlua::Error::external)?;
  Ok(EventRegistration {
    names,
    scope,
    await_completion,
    function,
  })
}

/// Stores a validated subscription under each of its event names and returns its id.
fn insert_registration(
  subscriptions: &mut EventSubscriptions,
  registration: EventRegistration,
  owner: SubscriptionOwner,
) -> u64 {
  let id = subscriptions.allocate_id();
  let EventRegistration {
    names,
    scope,
    await_completion,
    function,
  } = registration;
  for name in names {
    subscriptions.insert(name, EventSubscription {
      id,
      scope: scope.clone(),
      owner: owner.clone(),
      await_completion,
      function: function.clone(),
    });
  }
  id
}

fn register_command(
  lua: &Lua,
  namespace: &Table,
  queue: &Rc<RefCell<VecDeque<RuntimeCommand>>>,
  in_callback: &Rc<Cell<bool>>,
  name: &str,
  command: RuntimeCommand,
) -> LuaResult<()> {
  let queue = Rc::clone(queue);
  let in_callback = Rc::clone(in_callback);
  namespace.set(
    name,
    lua.create_function(move |_, ()| {
      ensure_command_context(&in_callback)?;
      queue.borrow_mut().push_back(command.clone());
      Ok(())
    })?,
  )?;
  Ok(())
}

/// Reads the single options table used by every command. A missing value becomes an empty table.
fn command_options(lua: &Lua, value: Option<&Value>) -> LuaResult<Table> {
  match value {
    None | Some(Value::Nil) => lua.create_table(),
    Some(Value::Table(table)) => Ok(table.clone()),
    Some(_) => Err(mlua::Error::external("command arguments must be a table")),
  }
}

fn option_callback(options: &Table) -> LuaResult<Option<Function>> {
  options.get::<Option<Function>>("callback")
}

fn option_id(options: &Table, key: &str) -> LuaResult<Option<u64>> {
  options
    .get::<Option<String>>(key)?
    .map(|id| parse_runtime_id(&id))
    .transpose()
}

fn option_string(options: &Table, key: &str) -> LuaResult<Option<String>> {
  options.get::<Option<String>>(key)
}

fn option_focus(options: &Table, default: bool) -> LuaResult<bool> {
  Ok(options.get::<Option<bool>>("focus")?.unwrap_or(default))
}

fn option_string_array(options: &Table, key: &str) -> LuaResult<Option<Vec<String>>> {
  let Some(value) = options.get::<Option<Value>>(key)? else {
    return Ok(None);
  };
  let Value::Table(table) = value else {
    return Err(mlua::Error::external(format!("'{key}' must be an array of strings")));
  };
  let mut items = Vec::new();
  for item in table.sequence_values::<String>() {
    items.push(item?);
  }
  Ok(Some(items))
}

pub(crate) fn session_summary_to_lua(lua: &Lua, item: &HeadlessSession) -> LuaResult<Table> {
  let value = lua.create_table()?;
  value.set("id", item.id.as_str())?;
  value.set("name", item.name.as_str())?;
  value.set("workspace_count", item.workspaces)?;
  value.set("tab_count", item.tabs)?;
  Ok(value)
}

pub(crate) fn workspace_summary_to_lua(lua: &Lua, item: &HeadlessWorkspace) -> LuaResult<Table> {
  let value = lua.create_table()?;
  value.set("id", item.id.as_str())?;
  value.set("name", item.name.as_str())?;
  value.set("working_directory", item.working_directory.to_string_lossy().as_ref())?;
  value.set("selected", item.active)?;
  Ok(value)
}

pub(crate) fn tab_summary_to_lua(lua: &Lua, item: &HeadlessTab) -> LuaResult<Table> {
  let value = lua.create_table()?;
  value.set("id", item.id.as_str())?;
  if !item.name.is_empty() {
    value.set("name", item.name.as_str())?;
  }
  value.set("process", item.process.as_deref())?;
  value.set("directory", item.directory.as_deref().map(|path| path.to_string_lossy()))?;
  value.set("exit_code", item.exit_code)?;
  value.set("program_status", match &item.program_status {
    Some(status) => Value::Table(program_status_to_lua(lua, status)?),
    None => Value::Nil,
  })?;
  value.set("selected", item.active)?;
  Ok(value)
}

fn program_status_to_lua(lua: &Lua, status: &zmux::protocol::ProgramStatus) -> LuaResult<Table> {
  use zmux::protocol::ProgramStatusState;
  let value = lua.create_table()?;
  value.set("state", match status.state {
    ProgramStatusState::Idle => "idle",
    ProgramStatusState::Working => "working",
    ProgramStatusState::Done => "done",
    ProgramStatusState::Blocked => "blocked",
    ProgramStatusState::Error => "error",
  })?;
  value.set("app", status.app.as_deref())?;
  value.set("kind", status.kind.as_deref())?;
  value.set("message", status.message.as_deref())?;
  Ok(value)
}

pub(crate) fn summaries_to_lua<T>(
  lua: &Lua,
  items: &[T],
  convert: impl Fn(&Lua, &T) -> LuaResult<Table>,
) -> LuaResult<Table> {
  let values = lua.create_table_with_capacity(items.len(), 0)?;
  for (index, item) in items.iter().enumerate() {
    values.set(index + 1, convert(lua, item)?)?;
  }
  Ok(values)
}

/// Resolves an explicit `id` option, falling back to the active entity in the current snapshot.
fn resolve_command_id(
  options: &Table,
  snapshot: &Rc<RefCell<AppSnapshot>>,
  domain: &str,
) -> LuaResult<Option<u64>> {
  if let Some(id) = option_id(options, "id")? {
    return Ok(Some(id));
  }
  let snapshot = snapshot.borrow();
  let id = match domain {
    "session" => snapshot.session.as_ref().map(|session| session.id),
    "workspace" => snapshot
      .session
      .as_ref()
      .map(|session| session.active_workspace_id),
    "tab" => snapshot
      .active_tab
      .and_then(|index| snapshot.tabs.get(index))
      .map(|tab| tab.id),
    _ => None,
  };
  Ok(id)
}

fn ensure_command_context(in_callback: &Cell<bool>) -> LuaResult<()> {
  if in_callback.get() {
    Ok(())
  } else {
    Err(mlua::Error::external(
      "runtime cmd functions may only be called from key or event callbacks",
    ))
  }
}

fn first_executable_line(source: &str) -> Option<&str> {
  let bytes = source.as_bytes();
  let mut index = 0;
  loop {
    while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
      index += 1;
    }
    if index == bytes.len() {
      return None;
    }
    if bytes.get(index..index + 2) == Some(b"--") {
      index += 2;
      if bytes.get(index) == Some(&b'[') {
        let mut delimiter_end = index + 1;
        while bytes.get(delimiter_end) == Some(&b'=') {
          delimiter_end += 1;
        }
        if bytes.get(delimiter_end) == Some(&b'[') {
          let equals = delimiter_end - index - 1;
          let closing = format!("]{}]", "=".repeat(equals));
          let content_start = delimiter_end + 1;
          let closing_offset = source.get(content_start..)?.find(&closing)?;
          index = content_start + closing_offset + closing.len();
          continue;
        }
      }
      index = bytes[index..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |newline| index + newline + 1);
      continue;
    }
    if bytes.get(index..index + 2) == Some(b"#!") {
      index = bytes[index..]
        .iter()
        .position(|byte| *byte == b'\n')
        .map_or(bytes.len(), |newline| index + newline + 1);
      continue;
    }
    let line_end = bytes[index..]
      .iter()
      .position(|byte| *byte == b'\n')
      .map_or(bytes.len(), |newline| index + newline);
    return source.get(index..line_end).map(str::trim);
  }
}

fn validate_file_config_api_version(source: &str) -> LuaResult<()> {
  let declaration = first_executable_line(source);
  let Some(declaration) = declaration else {
    return Err(mlua::Error::external(format!(
      "configuration must declare opt.config_version = {CONFIG_API_VERSION} as its first executable statement"
    )));
  };
  let Some(value) = declaration
    .strip_prefix("opt.config_version")
    .map(str::trim_start)
    .and_then(|value| value.strip_prefix('='))
  else {
    return Err(mlua::Error::external(format!(
      "configuration must declare opt.config_version = {CONFIG_API_VERSION} as its first executable statement"
    )));
  };
  let version = value
    .split_once("--")
    .map_or(value, |(version, _)| version)
    .trim()
    .parse::<u32>()
    .map_err(|_| {
      mlua::Error::external(format!(
        "configuration must declare opt.config_version = {CONFIG_API_VERSION} as its first executable statement"
      ))
    })?;
  if version != CONFIG_API_VERSION {
    return Err(mlua::Error::external(format!(
      "config API version {version} is not supported; this program supports version {CONFIG_API_VERSION}"
    )));
  }
  Ok(())
}

pub fn load_file_with_context(
  path: &Path,
  arguments: &[String],
  launch: LaunchState,
) -> LuaResult<AppConfig> {
  let path = absolute_path(path).map_err(mlua::Error::external)?;
  let source = std::fs::read_to_string(&path).map_err(mlua::Error::external)?;
  validate_file_config_api_version(&source)?;
  let config = load_config_with_source_path(&source, arguments, launch, Some(&path))?;
  if config.config_api_version.is_none() {
    return Err(mlua::Error::external(format!(
      "configuration must declare opt.config_version = {CONFIG_API_VERSION}"
    )));
  }
  Ok(config)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn invoke_focused_key(
    config: &AppConfig,
    code: crossterm::event::KeyCode,
    modifiers: crossterm::event::KeyModifiers,
  ) -> Vec<RuntimeCommand> {
    let (_, callback, handle) = config
      .lua
      .focused_ui_on_key()
      .expect("focused UI has an on_key callback");
    config
      .lua
      .invoke_ui_key_callback(&callback, handle, crossterm::event::KeyEvent::new(code, modifiers))
      .expect("invoke focused UI key callback")
  }

  #[test]
  fn lua_exposes_program_and_config_api_versions() {
    load_config(
      "assert(type(zmux.version) == 'string' and #zmux.version > 0)\nassert(zmux.config_api_version == 1)",
    )
    .expect("runtime version metadata");
  }

  #[test]
  fn embedded_vendor_modules_are_available_through_require_and_import() {
    load_config(
      r#"
        opt.config_version = 1
        local fun = require("fun")
        assert(type(fun.map) == "function")
        assert(require("fun") == fun)
        assert(import("fun") == fun)

        local choose, default = require("switch")()
        assert(choose("yes")({ yes = "matched", [default] = "fallback" }) == "matched")
      "#,
    )
    .expect("embedded vendor modules should load without package.path changes");
  }

  #[test]
  fn ui_picker_namespace_exposes_item_file_and_directory_pickers() {
    load_config(
      r#"
        assert(type(cmd.ui.pick) == "table")
        assert(type(cmd.ui.pick.item) == "function")
        assert(type(cmd.ui.pick.file) == "function")
        assert(type(cmd.ui.pick.dir) == "function")
      "#,
    )
    .expect("built-in picker namespace");
  }

  #[test]
  fn focused_ui_key_exposes_typed_text_without_losing_key_modifiers() {
    let config = load_config(
      r#"
        local modal = cmd.ui.create({
          type = "modal",
          content = cmd.ui.text({ text = "Key test" }),
          on_key = function(_, key)
            last_key = key.key
            last_text = key.text
            last_ctrl = key.ctrl
          end,
        })
        modal.show()
      "#,
    )
    .expect("focused UI key test");
    let (_, callback, handle) = config
      .lua
      .focused_ui_on_key()
      .expect("focused modal callback");
    config
      .lua
      .invoke_ui_key_callback(
        &callback,
        handle.clone(),
        crossterm::event::KeyEvent::new(
          crossterm::event::KeyCode::Char('-'),
          crossterm::event::KeyModifiers::SHIFT,
        ),
      )
      .expect("invoke shifted punctuation");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("last_text")
        .expect("typed text"),
      "_"
    );
    assert!(
      !config
        .lua
        .lua
        .globals()
        .get::<bool>("last_ctrl")
        .expect("Ctrl state")
    );

    let (_, callback, handle) = config
      .lua
      .focused_ui_on_key()
      .expect("focused modal callback");
    config
      .lua
      .invoke_ui_key_callback(
        &callback,
        handle,
        crossterm::event::KeyEvent::new(
          crossterm::event::KeyCode::Char('i'),
          crossterm::event::KeyModifiers::CONTROL,
        ),
      )
      .expect("invoke Ctrl-I");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("last_key")
        .expect("key notation"),
      "<C-i>"
    );
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("last_ctrl")
        .expect("Ctrl state")
    );
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<Option<String>>("last_text")
        .expect("no typed text")
        .is_none()
    );
  }

  #[test]
  fn generic_item_picker_returns_selected_value() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config(
      r#"
        selected_item = nil
        cmd.key.bind("pi", function()
          cmd.ui.pick.item({ "one", "two" }, function(value)
            selected_item = value
          end)
        end)
      "#,
    )
    .expect("item picker binding");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("pi").expect("item picker key"))
      .expect("item picker binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open item picker");

    invoke_focused_key(&config, KeyCode::Down, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);

    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_item")
        .expect("selected item"),
      "two"
    );
  }

  #[test]
  fn directory_picker_selects_start_directory_and_file_picker_filters_files() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let directory = std::env::temp_dir().join(format!(
      "zmux-config-path-picker-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    std::fs::create_dir_all(&directory).expect("create picker directory");
    let child_directory = directory.join("child");
    std::fs::create_dir_all(&child_directory).expect("create child picker directory");
    let file = directory.join("target-file.txt");
    std::fs::write(&file, "content").expect("create picker file");
    let source = format!(
      r#"
        selected_directory = nil
        selected_file = nil
        selected_child = nil
        cmd.key.bind("pd", function()
          cmd.ui.pick.dir([=[{}]=], function(path) selected_directory = path end)
        end)
        cmd.key.bind("pf", function()
          cmd.ui.pick.file([=[{}]=], function(path) selected_file = path end)
        end)
        cmd.key.bind("pn", function()
          cmd.ui.pick.dir([=[{}]=], function(path) selected_child = path end)
        end)
      "#,
      directory.display(),
      directory.display(),
      directory.display(),
    );
    let config = load_config(&source).expect("path picker bindings");

    let directory_binding = config
      .keymap
      .binding_for(&parse_key_notation("pd").expect("directory picker key"))
      .expect("directory picker binding");
    config
      .lua
      .invoke_key_callback(&directory_binding)
      .expect("open directory picker");
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_directory")
        .expect("selected directory"),
      directory.to_string_lossy()
    );

    let file_binding = config
      .keymap
      .binding_for(&parse_key_notation("pf").expect("file picker key"))
      .expect("file picker binding");
    config
      .lua
      .invoke_key_callback(&file_binding)
      .expect("open file picker");
    for character in "target-file".chars() {
      invoke_focused_key(&config, KeyCode::Char(character), KeyModifiers::NONE);
    }
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_file")
        .expect("selected file"),
      file.to_string_lossy()
    );

    let child_binding = config
      .keymap
      .binding_for(&parse_key_notation("pn").expect("child directory picker key"))
      .expect("child directory picker binding");
    config
      .lua
      .invoke_key_callback(&child_binding)
      .expect("open child directory picker");
    for character in "child".chars() {
      invoke_focused_key(&config, KeyCode::Char(character), KeyModifiers::NONE);
    }
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_child")
        .expect("selected child directory"),
      child_directory.to_string_lossy()
    );

    std::fs::remove_dir_all(directory).expect("remove picker directory");
  }

  #[test]
  fn path_pickers_toggle_hidden_entries_with_ctrl_h_and_reset_on_reopen() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let directory = std::env::temp_dir().join(format!(
      "zmux-config-path-toggle-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let hidden_directory = directory.join(".hidden-directory");
    let visible_directory = directory.join("visible-directory");
    let hidden_file = directory.join(".hidden-file");
    let plain_file = directory.join("helper.txt");
    std::fs::create_dir_all(&hidden_directory).expect("create hidden picker directory");
    std::fs::create_dir_all(&visible_directory).expect("create visible picker directory");
    std::fs::write(&hidden_file, "hidden").expect("create hidden picker file");
    std::fs::write(&plain_file, "plain").expect("create plain picker file");
    let source = format!(
      r#"
        selected_hidden_dir = nil
        selected_hidden_file = nil
        selected_after_reset = nil
        selected_plain_h = nil
        cmd.key.bind("phd", function()
          cmd.ui.pick.dir([=[{}]=], function(path) selected_hidden_dir = path end)
        end)
        cmd.key.bind("phf", function()
          cmd.ui.pick.file([=[{}]=], function(path) selected_hidden_file = path end)
        end)
        cmd.key.bind("prs", function()
          cmd.ui.pick.dir([=[{}]=], function(path) selected_after_reset = path end)
        end)
        cmd.key.bind("pph", function()
          cmd.ui.pick.file([=[{}]=], function(path) selected_plain_h = path end)
        end)
      "#,
      directory.display(),
      directory.display(),
      directory.display(),
      directory.display(),
    );
    let config = load_config(&source).expect("hidden picker bindings");
    let open = |config: &AppConfig, sequence: &str| {
      let binding = config
        .keymap
        .binding_for(&parse_key_notation(sequence).expect("picker key"))
        .expect("picker binding");
      config
        .lua
        .invoke_key_callback(&binding)
        .expect("open picker");
    };
    let type_text = |config: &AppConfig, value: &str| {
      for character in value.chars() {
        invoke_focused_key(config, KeyCode::Char(character), KeyModifiers::NONE);
      }
    };

    open(&config, "phd");
    type_text(&config, "hidden-directory");
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<Option<String>>("selected_hidden_dir")
        .expect("hidden directory selection")
        .is_none(),
      "hidden directories must not be selectable before the toggle"
    );
    invoke_focused_key(&config, KeyCode::Char('h'), KeyModifiers::CONTROL);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_hidden_dir")
        .expect("selected hidden directory"),
      hidden_directory.to_string_lossy(),
      "toggled hidden directory should be navigable and selectable"
    );

    open(&config, "prs");
    type_text(&config, "hidden-directory");
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<Option<String>>("selected_after_reset")
        .expect("selection after reopen")
        .is_none(),
      "hidden mode must reset when a new picker opens"
    );
    invoke_focused_key(&config, KeyCode::Char('h'), KeyModifiers::CONTROL);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_after_reset")
        .expect("selection after toggling again"),
      hidden_directory.to_string_lossy(),
      "hidden mode should be available again after a fresh toggle"
    );

    open(&config, "phf");
    type_text(&config, ".hidden-file");
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<Option<String>>("selected_hidden_file")
        .expect("hidden file selection")
        .is_none(),
      "hidden files must not be selectable before the toggle"
    );
    invoke_focused_key(&config, KeyCode::Char('h'), KeyModifiers::CONTROL);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_hidden_file")
        .expect("selected hidden file"),
      hidden_file.to_string_lossy(),
      "toggled hidden file should be selectable in the file picker"
    );

    open(&config, "pph");
    type_text(&config, "helper");
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected_plain_h")
        .expect("selection with plain h in query"),
      plain_file.to_string_lossy(),
      "plain h must remain available for fuzzy queries"
    );

    std::fs::remove_dir_all(directory).expect("remove hidden picker directory");
  }

  #[test]
  fn path_picker_uses_the_initial_query() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let directory = std::env::temp_dir().join(format!(
      "zmux-config-initial-query-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    std::fs::create_dir_all(&directory).expect("create picker directory");
    let target = directory.join("target-file.txt");
    let other = directory.join("other-file.txt");
    std::fs::write(&target, "target").expect("write target file");
    std::fs::write(&other, "other").expect("write other file");
    let source = format!(
      r#"
        selected = nil
        cmd.event.on("TabSelected", function()
          cmd.ui.pick.file([=[{}]=], function(path) selected = path end, {{ query = "target" }})
        end)
      "#,
      directory.display(),
    );
    let config = load_config(&source).expect("initial query path picker config");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("open path picker");

    let area = ratatui::layout::Rect::new(0, 0, 80, 12);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(contents.contains("> target"), "query should be prefilled: {contents}");
    assert!(!contents.contains("other-file.txt"), "initial query should filter entries");

    let (_, key_callback, handle) = config.lua.focused_ui_on_key().expect("picker key callback");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        crossterm::event::KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
      )
      .expect("select target file");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected")
        .expect("selected path"),
      target.to_string_lossy()
    );

    std::fs::remove_dir_all(directory).expect("remove initial query picker directory");
  }

  #[test]
  fn fs_read_dir_requires_an_absolute_path_and_returns_sorted_entries() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-config-read-dir-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let hidden_directory = directory.join(".hidden-directory");
    let hidden_file = directory.join(".hidden-file");
    let child_directory = directory.join("z-directory");
    let child_file = directory.join("a-file.txt");
    std::fs::create_dir_all(&hidden_directory).expect("create hidden child directory");
    std::fs::create_dir_all(&child_directory).expect("create child directory");
    std::fs::write(&hidden_file, "hidden").expect("create hidden child file");
    std::fs::write(&child_file, "test").expect("create child file");

    let source = format!(
      r#"
        opt.config_version = 1
        local entries = cmd.fs.read_dir([=[{}]=])
        assert(#entries == 2)
        assert(entries[1].name == "a-file.txt")
        assert(entries[1].path == [=[{}]=])
        assert(entries[1].is_file and not entries[1].is_dir)
        assert(entries[2].name == "z-directory")
        assert(entries[2].path == [=[{}]=])
        assert(entries[2].is_dir and not entries[2].is_file)

        local with_hidden = cmd.fs.read_dir([=[{}]=], {{ show_hidden = true }})
        assert(#with_hidden == 4)
        assert(with_hidden[1].name == ".hidden-directory")
        assert(with_hidden[2].name == ".hidden-file")

        local directories = cmd.fs.read_dir([=[{}]=], {{ dirs_only = true }})
        assert(#directories == 1 and directories[1].name == "z-directory")
        local all_directories = cmd.fs.read_dir([=[{}]=], {{ dirs_only = true, show_hidden = true }})
        assert(#all_directories == 2)
        assert(all_directories[1].name == ".hidden-directory")
        assert(all_directories[2].name == "z-directory")

        local ok = pcall(cmd.fs.read_dir, "relative")
        assert(not ok)
      "#,
      directory.display(),
      child_file.display(),
      child_directory.display(),
      directory.display(),
      directory.display(),
      directory.display(),
    );
    load_config(&source).expect("read directory from Lua config");

    std::fs::remove_dir_all(directory).expect("remove temporary directory");
  }

  #[test]
  fn fs_parent_returns_absolute_parent_and_nil_at_root() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-config-parent-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let parent = directory
      .parent()
      .expect("temporary directory has a parent");
    let current_directory = std::env::current_dir().expect("current directory");
    let root = current_directory
      .ancestors()
      .last()
      .expect("absolute paths have a root");
    let source = format!(
      r#"
        local parent = cmd.fs.parent([=[{}]=])
        assert(parent == [=[{}]=])
        assert(cmd.fs.parent([=[{}]=]) == nil)
        assert(not pcall(cmd.fs.parent, "relative"))
      "#,
      directory.display(),
      parent.display(),
      root.display(),
    );
    load_config(&source).expect("parent path helper");
  }

  #[test]
  fn require_searches_the_config_directory_before_standard_paths() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-config-require-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    std::fs::create_dir_all(&directory).expect("create temporary config directory");
    let root = directory.join("zmux.lua");
    let module_name = format!("zmux_import_base_{}", std::process::id());
    std::fs::write(
      &root,
      format!(
        "opt.config_version = 1\nlocal bars = require('{module_name}')\nassert(bars.value == 'from config directory')\nassert(import('{module_name}') == bars)"
      ),
    )
    .expect("write root configuration");
    std::fs::write(
      directory.join(format!("{module_name}.lua")),
      "return { value = 'from config directory' }",
    )
    .expect("write module beside root configuration");

    load_file_with_context(&root, &[], LaunchState::default())
      .unwrap_or_else(|error| panic!("require should find modules beside the config: {error}"));

    std::fs::remove_dir_all(directory).expect("remove temporary config directory");
  }

  #[test]
  fn imports_resolve_relative_to_each_lua_source_and_cache_by_path() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-config-import-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    std::fs::create_dir_all(directory.join("bare")).expect("create bare module directory");
    std::fs::create_dir_all(directory.join("one")).expect("create first relative module directory");
    std::fs::create_dir_all(directory.join("two"))
      .expect("create second relative module directory");
    let root = directory.join("zmux.lua");
    let package_path = directory.display().to_string().replace('\\', "/");
    std::fs::write(
      &root,
      format!(
        r#"
          opt.config_version = 1
          package.path = [=[{package_path}/?.lua;]=] .. package.path
          local bare = import("bare.main")
          assert(bare.value == "bare:nested" and bare.name == "bare.main")
          local one = import("./one.main")
          local two = import("./two.main")
          assert(one.value == "one" and one.name == "./one.main")
          assert(two.value == "two" and two.name == "./two.main")
          assert(import("./one.main") == one)
          assert(one.helper_runs == 1 and two.helper_runs == 1)
        "#
      ),
    )
    .expect("write root configuration");
    std::fs::write(
      directory.join("bare/main.lua"),
      "return { value = import('./nested') .. ':nested', name = ... }",
    )
    .expect("write bare module");
    std::fs::write(directory.join("bare/nested.lua"), "return 'bare'")
      .expect("write nested bare module");
    std::fs::write(
      directory.join("one/main.lua"),
      "local helper = import('./helper')\nreturn { value = helper.value, helper_runs = helper.runs, name = ... }", 
    )
    .expect("write first relative module");
    std::fs::write(
      directory.join("one/helper.lua"),
      "_G.one_helper_runs = (_G.one_helper_runs or 0) + 1\nreturn { value = 'one', runs = _G.one_helper_runs }",
    )
    .expect("write first relative helper");
    std::fs::write(
      directory.join("two/main.lua"),
      "local helper = import('./helper')\nreturn { value = helper.value, helper_runs = helper.runs, name = ... }", 
    )
    .expect("write second relative module");
    std::fs::write(
      directory.join("two/helper.lua"),
      "_G.two_helper_runs = (_G.two_helper_runs or 0) + 1\nreturn { value = 'two', runs = _G.two_helper_runs }",
    )
    .expect("write second relative helper");

    load_file_with_context(&root, &[], LaunchState::default())
      .unwrap_or_else(|error| panic!("configuration imports should load: {error}"));

    std::fs::remove_dir_all(directory).expect("remove temporary import directory");
  }

  #[test]
  fn declared_config_api_version_must_be_supported() {
    let error = match load_config("opt.config_version = 5") {
      Ok(_) => panic!("unsupported config API must be rejected"),
      Err(error) => error,
    };
    assert!(error.to_string().contains("config API version 5"));
    assert!(error.to_string().contains("supports version 1"));
  }

  #[test]
  fn config_files_must_declare_the_config_api_version() {
    let directory = std::env::temp_dir().join(format!(
      "zmux-config-version-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    std::fs::create_dir_all(&directory).expect("create temporary config directory");
    let path = directory.join("zmux.lua");
    std::fs::write(&path, "error('config without a version must not execute')")
      .expect("write temporary config");

    let error = match load_file_with_context(&path, &[], LaunchState::default()) {
      Ok(_) => panic!("config files without a version must be rejected"),
      Err(error) => error,
    };
    assert!(
      error
        .to_string()
        .contains("must declare opt.config_version = 1")
    );

    std::fs::write(&path, "opt.config_version = 5\nerror('stale config must not execute')")
      .expect("write unsupported config");
    let error = match load_file_with_context(&path, &[], LaunchState::default()) {
      Ok(_) => panic!("unsupported config files must be rejected"),
      Err(error) => error,
    };
    assert!(error.to_string().contains("config API version 5"));
    assert!(!error.to_string().contains("stale config must not execute"));

    std::fs::write(
      &path,
      "--[[ config header\nmultiline comment ]]\nopt.config_version = 1 -- current API",
    )
    .expect("write versioned config");
    let config = load_file_with_context(&path, &[], LaunchState::default())
      .unwrap_or_else(|error| panic!("supported config API version should load: {error}"));
    assert_eq!(config.config_api_version, Some(CONFIG_API_VERSION));

    std::fs::remove_dir_all(directory).expect("remove temporary config directory");
  }

  fn snapshot() -> AppSnapshot {
    AppSnapshot {
      session: None,
      last_error: None,
      tabs: vec![
        TabSnapshot {
          id: 10,
          name: "1".to_owned(),
          index: 1,
          process: Some("shell-one".to_owned()),
          directory: None,
          selected: false,
          previous: false,
          exit_code: None,
          program_status: None,
        },
        TabSnapshot {
          id: 20,
          name: String::new(),
          index: 2,
          process: Some("shell-two".to_owned()),
          directory: None,
          selected: true,
          previous: false,
          exit_code: None,
          program_status: None,
        },
      ],
      active_tab: Some(1),
      leader_mode: true,
      terminal_rows: 40,
      terminal_columns: 120,
    }
  }

  // Developer approved: do not remove.
  #[test]
  fn pre_attach_handlers_receive_arguments_and_mutate_launch_state() {
    let launch = LaunchState {
      command: "list".to_owned(),
      session_name: None,
      create_if_missing: false,
      fail_if_exists: false,
      require_session: true,
      picker_query: None,
      working_directory: "/work".into(),
    };
    let config = load_config_with_context(
      r#"
            assert(args[1] == "list")
            assert(args[2] == "-a")
            cmd.event.on("PreAttach", function(event)
                assert(event.name == "PreAttach")
                launch.session = "alpha"
                launch.working_directory = "/workspace/alpha"
                launch.create_if_missing = true
                cmd.tab.create()
            end, { await = true })
            cmd.event.on("ClientLoaded", function(event)
                assert(event.name == "ClientLoaded")
            end)
            "#,
      &["list".to_owned(), "-a".to_owned()],
      launch,
    )
    .expect("startup Lua configuration");

    let handlers = config.lua.event_handlers("PreAttach");
    assert_eq!(handlers.len(), 1);
    assert!(handlers[0].await_completion);
    assert_eq!(
      config
        .lua
        .invoke_event_handler(&handlers[0], &AppEvent {
          name: "PreAttach".to_owned(),
          ..AppEvent::default()
        })
        .expect("run PreAttach handler"),
      vec![RuntimeCommand::NewTab {
        workspace_id: None,
        name: None,
        callback: None,
        command: None,
        focus: true,
      }]
    );
    let launch = config.lua.launch_state().expect("launch state");
    assert_eq!(launch.session_name.as_deref(), Some("alpha"));
    assert_eq!(launch.working_directory, PathBuf::from("/workspace/alpha"));
    assert!(launch.create_if_missing);

    let handlers = config.lua.event_handlers("ClientLoaded");
    assert_eq!(handlers.len(), 1);
    assert!(!handlers[0].await_completion);
    config
      .lua
      .invoke_event_handler(&handlers[0], &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("run ClientLoaded handler");
  }

  #[test]
  fn launch_picker_query_is_visible_to_pre_attach_hooks() {
    let config = load_config_with_context(
      r#"
        cmd.event.on("PreAttach", function()
          assert(launch.picker_query == "wo")
          launch.picker_query = "work"
        end)
      "#,
      &["list".to_owned(), "--attach".to_owned(), "wo".to_owned()],
      LaunchState {
        command: "list".to_owned(),
        session_name: None,
        create_if_missing: false,
        fail_if_exists: false,
        require_session: true,
        picker_query: Some("wo".to_owned()),
        working_directory: "/work".into(),
      },
    )
    .expect("launch query config");
    let callback = config.lua.event_handlers("PreAttach").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "PreAttach".to_owned(),
        ..AppEvent::default()
      })
      .expect("run PreAttach hook");
    let launch = config.lua.launch_state().expect("launch state");
    assert_eq!(launch.picker_query.as_deref(), Some("work"));
  }

  #[test]
  fn session_picker_receives_the_initial_query() {
    let config = load_config(
      r#"
        observed_query = "unset"
        cmd.session.ui.pick = function(callback, options)
          observed_query = options and options.query
          callback("7")
        end
      "#,
    )
    .expect("session picker override config");
    let (completion, _) = config
      .lua
      .start_session_picker(Some("work"))
      .expect("start Session picker with query");
    assert!(completion.is_complete());
    assert_eq!(completion.selected(), Some("7".to_owned()));
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("observed_query")
        .expect("picker query"),
      "work"
    );
  }

  #[test]
  fn pre_attach_server_mutations_are_queued_in_order_for_the_target_session() {
    let config = load_config_with_context(
      r#"
        cmd.event.on("PreAttach", function()
          cmd.pre_attach.session.update({ name = "renamed" })
          cmd.pre_attach.workspace.create({ working_directory = "/work/second", name = "second" })
          cmd.pre_attach.tab.create({ workspace = "7", name = "shell" })
        end)
      "#,
      &[],
      LaunchState {
        command: "attach".to_owned(),
        session_name: Some("project".to_owned()),
        create_if_missing: false,
        fail_if_exists: false,
        require_session: true,
        picker_query: None,
        working_directory: "/work".into(),
      },
    )
    .expect("PreAttach server command config");
    let callback = config.lua.event_handlers("PreAttach").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "PreAttach".to_owned(),
        ..AppEvent::default()
      })
      .expect("queue server mutations");
    assert_eq!(commands, vec![
      RuntimeCommand::PreAttachServer {
        request: HeadlessRequest::SessionRename {
          id: Some("project".to_owned()),
          name: "renamed".to_owned(),
        },
        callback: None,
      },
      RuntimeCommand::PreAttachServer {
        request: HeadlessRequest::WorkspaceCreate {
          session_id: Some("renamed".to_owned()),
          name: Some("second".to_owned()),
          working_directory: "/work/second".into(),
          focus: false,
        },
        callback: None,
      },
      RuntimeCommand::PreAttachServer {
        request: HeadlessRequest::TabCreate {
          workspace_id: Some("7".to_owned()),
          name: Some("shell".to_owned()),
          command: None,
          focus: false,
        },
        callback: None,
      },
    ]);
  }

  #[test]
  fn config_loaded_is_a_supported_lifecycle_event() {
    let config = load_config(
      "cmd.event.on('ConfigLoaded', function(event) assert(event.name == 'ConfigLoaded') end)",
    )
    .expect("ConfigLoaded handler config");
    let handlers = config.lua.event_handlers("ConfigLoaded");
    assert_eq!(handlers.len(), 1);
    config
      .lua
      .invoke_event_handler(&handlers[0], &AppEvent {
        name: "ConfigLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("run ConfigLoaded handler");
  }

  #[test]
  fn event_handlers_can_listen_to_multiple_events() {
    assert!(load_config("cmd.event.on('tab_selected', function() end)").is_err());
    assert!(load_config("cmd.event.on('SessionSelected', function() end)").is_err());
    assert!(load_config("cmd.event.on('WorkspaceSelected', function() end)").is_err());
    let config = load_config(
      r#"
        cmd.event.on({"SessionCreated", "SessionClosed"}, function(event)
          assert(event.name == "SessionCreated" or event.name == "SessionClosed")
        end, { await = true })
      "#,
    )
    .expect("multi-event handler config");

    for name in ["SessionCreated", "SessionClosed"] {
      let handlers = config.lua.event_handlers(name);
      assert_eq!(handlers.len(), 1);
      assert!(handlers[0].await_completion);
      config
        .lua
        .invoke_event_handler(&handlers[0], &AppEvent {
          name: name.to_owned(),
          ..AppEvent::default()
        })
        .expect("run multi-event handler");
    }

    let config =
      load_config("cmd.event.on({'SessionChanged', 'WorkspaceChanged'}, function() end)")
        .expect("renamed active-context event config");
    for name in ["SessionChanged", "WorkspaceChanged"] {
      assert_eq!(config.lua.event_handlers(name).len(), 1);
    }
  }

  fn snapshot_with_tabs(tab_ids: &[u64]) -> AppSnapshot {
    AppSnapshot {
      session: Some(zmux::protocol::SessionSnapshot {
        id: 1,
        number: "main".to_owned(),
        workspaces: vec![zmux::protocol::WorkspaceSnapshot {
          id: 1,
          name: "project".to_owned(),
          explicit_name: None,
          working_directory: PathBuf::from("/work"),
          tabs: tab_ids
            .iter()
            .enumerate()
            .map(|(position, &id)| zmux::protocol::TabSnapshot {
              id,
              name: id.to_string(),
              index: position + 1,
              process: None,
              directory: None,
              exit_code: None,
              program_status: None,
            })
            .collect(),
          active_tab_id: tab_ids[0],
          previous_tab_id: None,
        }],
        active_workspace_id: 1,
        previous_workspace_id: None,
      }),
      ..AppSnapshot::default()
    }
  }

  fn tab_event(name: &str, tab_id: u64) -> AppEvent {
    AppEvent {
      name: name.to_owned(),
      session_number: Some("main".to_owned()),
      session_id: Some(1),
      workspace_id: Some(1),
      tab_id: Some(tab_id),
      ..AppEvent::default()
    }
  }

  #[test]
  fn scoped_subscriptions_registered_at_runtime_match_only_their_tab() {
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          cmd.event.on("TerminalInfoChanged", function() end, {
            session = 1,
            workspace = 1,
            tab = 2,
          })
        end)
      "#,
    )
    .expect("config with a runtime scoped subscription");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[1, 2]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("register scoped subscription");

    assert!(
      config
        .lua
        .matching_event_handlers(&tab_event("TerminalInfoChanged", 1))
        .is_empty()
    );
    assert_eq!(
      config
        .lua
        .matching_event_handlers(&tab_event("TerminalInfoChanged", 2))
        .len(),
      1
    );
  }

  #[test]
  fn runtime_ids_beyond_lua_number_precision_cross_the_boundary_as_strings() {
    // Above 2^53, LuaJIT numbers cannot represent every integer exactly.
    const LARGE_TAB_ID: u64 = 5_436_976_637_327_441_920;
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          assert(type(g.session.id) == "string")
          assert(g.active_workspace.tabs[1].id == "5436976637327441920")
          assert(g.session.name == "main")
          cmd.event.on("TabSelected", function() end, { tab = g.active_workspace.tabs[1].id })
          cmd.tab.update({ id = g.active_workspace.tabs[1].id, name = "build" })
        end)
      "#,
    )
    .expect("config that uses string runtime identifiers");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[LARGE_TAB_ID]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("run string identifier callback");
    assert_eq!(commands, vec![RuntimeCommand::RenameTab {
      id: LARGE_TAB_ID,
      name: Some("build".to_owned()),
    }]);
    assert_eq!(
      config
        .lua
        .matching_event_handlers(&tab_event("TabSelected", LARGE_TAB_ID))
        .len(),
      1
    );
  }

  #[test]
  fn event_scopes_must_be_valid_for_the_event_and_name_an_existing_object() {
    let error = load_config("cmd.event.on('TabCreated', function() end, { tab = 1 })")
      .err()
      .expect("TabCreated cannot be scoped by tab")
      .to_string();
    assert!(error.contains("cannot be scoped by tab"), "{error}");
    assert!(load_config("cmd.event.on('TabSelected', function() end, { tab = 1 })").is_err());
    assert!(
      load_config("cmd.event.on('ClientLoaded', function() end, { session = 'main' })").is_err()
    );
    assert!(load_config("cmd.event.on('ClientLoaded', function() end, { bogus = true })").is_err());
  }

  #[test]
  fn session_scopes_use_session_ids_only() {
    assert!(
      load_config("cmd.event.on('SessionChanged', function() end, { session = 'main' })").is_err()
    );
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          cmd.event.on("SessionChanged", function() end, { session = 1 })
          assert(not pcall(cmd.event.on, "SessionChanged", function() end, { session = 2 }))
        end)
      "#,
    )
    .expect("config with session ID scopes");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[1]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("register session subscriptions");
    // Session 2 does not exist, so its registration is rejected.
    assert_eq!(config.lua.event_handlers("SessionChanged").len(), 1);
    let event = AppEvent {
      name: "SessionChanged".to_owned(),
      session_number: Some("renamed".to_owned()),
      session_id: Some(1),
      ..AppEvent::default()
    };
    assert_eq!(config.lua.matching_event_handlers(&event).len(), 1);
  }

  #[test]
  fn ui_node_tuples_scope_to_a_tab_created_at_runtime() {
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          -- Kept in a Lua global: a node's subscriptions end when its handle is released.
          kept_text = cmd.ui.text({
            text = "",
            events = {
              { { "TabClosed", "TabSelected" }, function() end, { tab = 2 } },
            },
          })
        end)
      "#,
    )
    .expect("config that creates a scoped UI node at runtime");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[1, 2]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("create scoped node");

    assert!(
      config
        .lua
        .ui_node_event_handlers(&tab_event("TabSelected", 1))
        .is_empty()
    );
    assert_eq!(
      config
        .lua
        .ui_node_event_handlers(&tab_event("TabSelected", 2))
        .len(),
      1
    );
  }

  #[test]
  fn cmd_tab_focus_warns_when_the_index_is_not_in_use() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          cmd.tab.focus({ index = 3 })
          cmd.tab.focus({ index = 1 })
        end)
      "#,
    )
    .expect("config that focuses tabs");
    let mut snapshot = snapshot_with_tabs(&[1]);
    snapshot.tabs = vec![TabSnapshot {
      id: 1,
      name: "1".to_owned(),
      index: 1,
      process: None,
      directory: None,
      selected: true,
      previous: false,
      exit_code: None,
      program_status: None,
    }];
    config.lua.sync_state(&snapshot).expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("run focus callback");
    let selections: Vec<_> = commands
      .into_iter()
      .filter(|command| matches!(command, RuntimeCommand::SelectTab(_)))
      .collect();
    assert_eq!(selections, vec![RuntimeCommand::SelectTab(1)]);

    let area = Rect::new(0, 0, 120, 20);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let rendered: String = buffer.content.iter().map(|cell| cell.symbol()).collect();
    assert!(rendered.contains("Tab 3 does not exist"));
  }

  #[test]
  fn cmd_tab_move_queues_a_move_and_tab_index_changed_is_scopable_by_tab() {
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          cmd.event.on("TabIndexChanged", function() end, { tab = 1 })
          cmd.tab.update({ id = 1, index = 2 })
        end)
      "#,
    )
    .expect("config that moves a tab");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[1]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("run move callback");
    assert_eq!(commands, vec![RuntimeCommand::MoveTab { id: 1, index: 2 }]);
    assert_eq!(config.lua.event_handlers("TabIndexChanged").len(), 1);
  }

  #[test]
  fn cmd_tab_rename_queues_a_rename_and_tab_renamed_is_scopable_by_tab() {
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          cmd.event.on("TabRenamed", function() end, { tab = 1 })
          cmd.tab.update({ id = 1, name = "build" })
        end)
      "#,
    )
    .expect("config that renames a tab");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[1]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("run rename callback");
    assert_eq!(commands, vec![RuntimeCommand::RenameTab {
      id: 1,
      name: Some("build".to_owned()),
    }]);
    assert_eq!(config.lua.event_handlers("TabRenamed").len(), 1);
    assert!(load_config("cmd.event.on('TabRenamed', function() end, { session = 1 })").is_err());
  }

  #[test]
  fn ui_node_destroy_removes_only_that_node_during_its_own_event() {
    let config = load_config(
      r#"
        a_text = cmd.ui.text({
          text = "a",
          events = {
            { "TabSelected", function(self) self.destroy() end },
          },
        })
        b_text = cmd.ui.text({ text = "b" })
        kept_row = cmd.ui.row({ a_text, b_text })
      "#,
    )
    .expect("config with self-destroying node");
    let globals = config.lua.lua.globals();
    let node_id = |name: &str| {
      globals
        .get::<Table>(name)
        .expect("node handle")
        .get::<u64>("__zmux_ui_node")
        .expect("node id")
    };
    let (a_id, b_id) = (node_id("a_text"), node_id("b_text"));
    let event = AppEvent {
      name: "TabSelected".to_owned(),
      ..AppEvent::default()
    };
    let callbacks = config.lua.ui_node_event_handlers(&event);
    assert_eq!(callbacks.len(), 1);
    for (node_id, functions, callback) in callbacks {
      assert_eq!(node_id, a_id);
      config
        .lua
        .invoke_ui_node_event_handler(&functions, &callback, &event)
        .expect("self-destroying callback");
    }
    assert!(!config.lua.ui_node_exists(a_id));
    assert!(config.lua.ui_node_exists(b_id));
  }

  #[test]
  fn ui_node_destroy_refuses_align_content() {
    let error = load_config(
      "local t = cmd.ui.text({ text = '' })\ncmd.ui.align({ content = t })\nt.destroy()",
    )
    .err()
    .expect("Align content cannot be destroyed")
    .to_string();
    assert!(error.contains("Align's content cannot be destroyed"), "{error}");
  }

  #[test]
  fn ui_node_events_are_name_tuples_and_reject_await() {
    assert!(
      load_config("cmd.ui.text({ text = '', events = { ['ClientLoaded'] = function() end } })")
        .is_err()
    );
    assert!(
      load_config(
        "cmd.ui.text({ text = '', events = { { 'ClientLoaded', function() end, { await = true } } } })",
      )
      .is_err()
    );
    load_config(
      "cmd.ui.text({ text = '', events = { { { 'ClientLoaded', 'TabSelected' }, function() end } } })",
    )
    .expect("name list tuple should load");
  }

  #[test]
  fn cmd_event_on_returns_a_handle_that_unsubscribes() {
    let config = load_config(
      r#"
        local subscription = cmd.event.on("TabSelected", function() end)
        subscription.unsubscribe()
      "#,
    )
    .expect("config that unsubscribes");
    assert!(config.lua.event_handlers("TabSelected").is_empty());
  }

  #[test]
  fn scoped_subscriptions_are_pruned_when_their_object_closes() {
    let config = load_config(
      r#"
        cmd.event.on("ClientLoaded", function()
          cmd.event.on("TabSelected", function() end, { tab = 2 })
          cmd.event.on("TabSelected", function() end)
        end)
      "#,
    )
    .expect("config with scoped and unscoped subscriptions");
    config
      .lua
      .sync_state(&snapshot_with_tabs(&[1, 2]))
      .expect("sync snapshot");
    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "ClientLoaded".to_owned(),
        ..AppEvent::default()
      })
      .expect("register subscriptions");
    assert_eq!(config.lua.event_handlers("TabSelected").len(), 2);

    config.lua.prune_closed_scopes(&snapshot_with_tabs(&[1]));
    assert_eq!(config.lua.event_handlers("TabSelected").len(), 1);
  }

  #[test]
  fn tabs_and_global_machine_expose_process_directory_and_host() {
    let config = load_config("").expect("empty config");
    let mut snapshot = snapshot_with_tabs(&[1]);
    snapshot.tabs = vec![TabSnapshot {
      id: 1,
      name: "1".to_owned(),
      index: 1,
      process: Some("nvim".to_owned()),
      directory: Some(PathBuf::from("/work/zmux")),
      selected: true,
      previous: false,
      exit_code: None,
      program_status: None,
    }];
    snapshot.active_tab = Some(0);
    config.lua.sync_state(&snapshot).expect("sync snapshot");

    let active: Table = config.lua.globals.get("active_tab").expect("active tab");
    assert_eq!(active.get::<Option<String>>("process").expect("process"), Some("nvim".to_owned()));
    assert_eq!(
      active
        .get::<Option<String>>("directory")
        .expect("directory"),
      Some("/work/zmux".to_owned())
    );
    let machine = config
      .lua
      .globals
      .get::<Option<String>>("machine")
      .expect("machine");
    assert_eq!(machine.as_deref(), crate::platform::host_name());
  }

  /// The bar tab nodes subscribe with a Tab scope, which is validated against
  /// the Session's tabs, so bar tests need a session-backed snapshot.
  fn session_snapshot() -> AppSnapshot {
    let mut state = snapshot();
    let tab = |id: u64, name: &str, index: usize, process: &str| -> zmux::protocol::TabSnapshot {
      zmux::protocol::TabSnapshot {
        id,
        name: name.to_owned(),
        index,
        process: Some(process.to_owned()),
        directory: None,
        exit_code: None,
        program_status: None,
      }
    };
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "1".to_owned(),
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 1,
        name: "ws".to_owned(),
        explicit_name: None,
        working_directory: "/work".into(),
        tabs: vec![tab(10, "1", 1, "shell-one"), tab(20, "", 2, "shell-two")],
        active_tab_id: 20,
        previous_tab_id: None,
      }],
      active_workspace_id: 1,
      previous_workspace_id: None,
    });
    state
  }

  // Developer approved: do not remove.
  #[test]
  fn sample_configuration_creates_mutable_top_and_bottom_bars() {
    let config = load_config(DEFAULT_CONFIG_SOURCE).expect("built-in Lua config");
    assert_eq!(config.config_api_version, Some(CONFIG_API_VERSION));
    assert_eq!(config.prefix_key, normalize_prefix_key("<C-Space>").expect("prefix"));
    assert_eq!(config.sequence_timeout, Duration::from_millis(700));
    let options = config.lua.sync_options().expect("bar options");
    assert_eq!((options.top_bars, options.bottom_bars), (1, 1));
    config
      .lua
      .sync_state(&session_snapshot())
      .expect("sync built-in bar state");
    let config_loaded = AppEvent {
      name: "ConfigLoaded".to_owned(),
      ..AppEvent::default()
    };
    for (_, functions, callback) in config.lua.ui_node_event_handlers(&config_loaded) {
      config
        .lua
        .invoke_ui_node_event_handler(&functions, &callback, &config_loaded)
        .expect("initialize built-in bar content");
    }

    let area = ratatui::layout::Rect::new(0, 0, 120, 2);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_bars(
      ratatui::layout::Rect::new(0, 0, 120, 1),
      ratatui::layout::Rect::new(0, 1, 120, 1),
      &mut buffer,
    );
    let rendered = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(rendered.contains("2:shell-two"));
    assert!(rendered.contains("shell-two · running"));

    let mut state = snapshot();
    state.last_error = Some("server unavailable".to_owned());
    config
      .lua
      .sync_state(&state)
      .expect("sync changed bar state");
    let error_changed = AppEvent {
      name: "LastErrorChanged".to_owned(),
      ..AppEvent::default()
    };
    for (_, functions, callback) in config.lua.ui_node_event_handlers(&error_changed) {
      config
        .lua
        .invoke_ui_node_event_handler(&functions, &callback, &error_changed)
        .expect("update the status Bar after an error event");
    }
    let mut refreshed = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_bars(
      ratatui::layout::Rect::new(0, 0, 120, 1),
      ratatui::layout::Rect::new(0, 1, 120, 1),
      &mut refreshed,
    );
    let rendered = refreshed
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(rendered.contains("Error: server unavailable"), "rendered bars: {rendered:?}");
  }

  #[test]
  fn built_in_bar_nodes_subscribe_only_to_relevant_state_events() {
    let config = load_config(DEFAULT_CONFIG_SOURCE).expect("built-in Lua config");
    config
      .lua
      .sync_state(&session_snapshot())
      .expect("sync built-in bar state");
    let config_loaded = AppEvent {
      name: "ConfigLoaded".to_owned(),
      ..AppEvent::default()
    };
    for (_, functions, callback) in config.lua.ui_node_event_handlers(&config_loaded) {
      config
        .lua
        .invoke_ui_node_event_handler(&functions, &callback, &config_loaded)
        .expect("initialize built-in bar content");
    }
    let node_handlers = |name: &str| {
      config.lua.ui_node_event_handlers(&AppEvent {
        name: name.to_owned(),
        ..AppEvent::default()
      })
    };
    // Leader text and its Align each subscribe to LeaderModeChanged.
    assert_eq!(node_handlers("LeaderModeChanged").len(), 2);
    // No bar node subscribes to terminal resizes.
    assert_eq!(node_handlers("TerminalResized").len(), 0);
    // One TabSelected handler per tab node (two tabs in the snapshot),
    // plus the bottom status text node, which also subscribes to it.
    assert_eq!(node_handlers("TabSelected").len(), 3);
    // Only the status text node subscribes to LastErrorChanged; the bottom
    // Bar's handler is an element event, not a node subscription.
    assert_eq!(node_handlers("LastErrorChanged").len(), 1);
  }

  // Developer approved: do not remove.
  #[test]
  fn repeated_ui_state_sync_does_not_exhaust_the_lua_stack() {
    let config = load_config(DEFAULT_CONFIG_SOURCE).expect("built-in Lua config");
    let state = snapshot();
    for frame in 0..700 {
      config
        .lua
        .sync_state(&state)
        .unwrap_or_else(|error| panic!("frame {frame}: sync state failed: {error:?}"));
      config
        .lua
        .sync_options()
        .unwrap_or_else(|error| panic!("frame {frame}: sync UI options failed: {error:?}"));
    }
  }

  // Developer approved: do not remove.
  #[test]
  fn which_key_options_accept_rows_and_percentages_with_a_sixty_percent_cap() {
    let config = load_config(
      r#"
            opt.ui.which.maxcolumns = 4
            opt.ui.which.maxheight = "90%"
            "#,
    )
    .expect("which-key configuration");
    let options = config.lua.sync_options().expect("UI options");
    assert_eq!(options.which.max_columns, 4);
    assert_eq!(options.which.max_height.rows(100), 60);

    let config = load_config(
      r#"
            opt.ui.which.maxheight = 20
            "#,
    )
    .expect("which-key row configuration");
    let options = config.lua.sync_options().expect("UI options");
    assert_eq!(options.which.max_height.rows(100), 20);
  }

  #[test]
  fn pty_border_options_accept_presets_styles_and_none() {
    let config = load_config(
      r#"
        opt.ui.pty.border = "rounded"
        opt.ui.pty.border_style = { fg = "cyan", bold = true }
      "#,
    )
    .expect("PTY border configuration");
    let options = config.lua.sync_options().expect("UI options");
    assert_eq!(options.pty.border, DrawerBorder::Rounded);
    let border_style = config.lua.resolve_style_source(&options.pty.border_style);
    assert_eq!(border_style.fg, Some(Color::Cyan));
    assert!(border_style.add_modifier.contains(Modifier::BOLD));

    let config = load_config("opt.ui.pty.border = 'none'").expect("borderless PTY config");
    let options = config.lua.sync_options().expect("UI options");
    assert_eq!(options.pty.border, DrawerBorder::None);

    let config = load_config("opt.ui.pty.border = 'zigzag'").expect("load invalid border value");
    assert!(config.lua.sync_options().is_err());
  }

  #[test]
  fn style_groups_resolve_references_and_themes_apply_only_when_requested() {
    let config = load_config(
      r#"
        cmd.style.create("base", { fg = "red", bold = true })
        cmd.style.create("derived", {
          fg = cmd.style.ref("base"),
          bold = cmd.style.ref("base"),
          italic = false,
        })
        cmd.style.create("untouched", { fg = "blue" })
        cmd.style.define_theme("spring", {}, {
          base = { fg = "green", bold = false },
        })
        assert(table.concat(cmd.style.themes(), ",") == "default,spring")

        local text = cmd.ui.text({ text = "X", style = cmd.style.ref("derived") })
        cmd.ui.create({
          type = "bar",
          content = text,
          style = cmd.style.ref("Bar"),
          visible = true,
        })
        cmd.event.on("ClientLoaded", function()
          cmd.style.apply_theme("spring")
        end)
        cmd.event.on("TabSelected", function()
          cmd.style.create("base", { fg = "yellow", bold = true })
        end)
      "#,
    )
    .expect("style groups and theme definitions");
    let area = ratatui::layout::Rect::new(0, 0, 12, 1);
    let bottom = ratatui::layout::Rect::new(0, 1, 12, 0);
    let mut before = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_bars(area, bottom, &mut before);
    assert_eq!(before[(0, 0)].style().fg, Some(Color::Red));
    assert!(
      config
        .lua
        .resolve_style("derived")
        .add_modifier
        .contains(Modifier::BOLD)
    );
    assert!(
      config
        .lua
        .resolve_style("derived")
        .sub_modifier
        .contains(Modifier::ITALIC)
    );

    let callbacks = config.lua.event_handlers("ClientLoaded");
    let commands = config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("apply style theme from callback");
    assert_eq!(commands, vec![RuntimeCommand::Redraw]);

    let mut after = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_bars(area, bottom, &mut after);
    assert_eq!(after[(0, 0)].style().fg, Some(Color::Green));
    assert!(!after[(0, 0)].style().add_modifier.contains(Modifier::BOLD));
    assert!(
      !config
        .lua
        .resolve_style("derived")
        .add_modifier
        .contains(Modifier::BOLD)
    );
    assert_eq!(config.lua.resolve_style("untouched").fg, Some(Color::Blue));

    let callbacks = config.lua.event_handlers("TabSelected");
    let commands = config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("update a group in the active theme");
    assert_eq!(commands, vec![RuntimeCommand::Redraw]);
    assert_eq!(config.lua.resolve_style("derived").fg, Some(Color::Yellow));
    assert!(
      config
        .lua
        .resolve_style("derived")
        .add_modifier
        .contains(Modifier::BOLD)
    );
  }

  #[test]
  fn themes_merge_fields_and_keep_color_references_live() {
    let config = load_config(
      r##"
        cmd.style.define_theme("ocean", {
          primary = "#112233",
          alias = "primary",
        }, {
          Test = { fg = "alias", bg = "#222222" },
        })
        cmd.style.define_theme("ocean", { accent = "#334455" }, {
          Test = { fg = "accent" },
        })
        cmd.style.apply_theme("ocean")
      "##,
    )
    .expect("merged theme definition");
    assert!(config.lua.take_warnings().is_empty(), "valid theme must not warn");
    let style = config.lua.resolve_style("Test");
    assert_eq!(style.fg, Some(Color::Rgb(51, 68, 85)));
    assert_eq!(style.bg, Some(Color::Rgb(34, 34, 34)));
  }

  #[test]
  fn defining_active_theme_updates_active_groups_immediately() {
    let config = load_config(
      r##"
        cmd.style.define_theme("default", { primary = "#abcdef" }, {
          Bar = { fg = "primary" },
        })
      "##,
    )
    .expect("active theme definition");
    assert!(config.lua.take_warnings().is_empty(), "valid theme must not warn");
    assert_eq!(config.lua.resolve_style("Bar").fg, Some(Color::Rgb(171, 205, 239)));
  }

  #[test]
  fn default_color_changes_update_themes_that_fall_back_to_them() {
    let config = load_config(
      r##"
        cmd.style.define_theme("ocean", {}, {
          Test = { fg = "muted" },
          Test2 = { fg = "red" },
        })
        cmd.style.apply_theme("ocean")
        cmd.event.on("TabSelected", function()
          cmd.style.define_theme("default", { muted = "#ff0000" }, {})
        end)
        cmd.event.on("WorkspaceChanged", function()
          cmd.style.define_theme("default", { red = "#123456" }, {})
        end)
      "##,
    )
    .expect("theme with default fallback");
    assert!(config.lua.take_warnings().is_empty(), "valid theme must not warn");
    assert_eq!(config.lua.resolve_style("Test").fg, Some(Color::Rgb(108, 112, 134)));

    let callbacks = config.lua.event_handlers("TabSelected");
    let commands = config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("redefine default color");
    assert_eq!(commands, vec![RuntimeCommand::Redraw]);
    assert_eq!(config.lua.resolve_style("Test").fg, Some(Color::Rgb(255, 0, 0)));

    let callbacks = config.lua.event_handlers("WorkspaceChanged");
    config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("redefine builtin color");
    assert_eq!(config.lua.resolve_style("Test2").fg, Some(Color::Rgb(18, 52, 86)));
  }

  #[test]
  fn invalid_theme_fields_warn_and_fall_back_at_definition_time() {
    let config = load_config(
      r##"
        cmd.style.define_theme("broken", {
          bad = "#zzzzzz",
          muted = "missing_color",
        }, {
          Bar = { fg = "missing_color", bold = "yes" },
        })
        cmd.style.apply_theme("broken")
      "##,
    )
    .expect("invalid theme definitions are recoverable");
    let warnings = config.lua.take_warnings();
    for expected in [
      "theme 'broken' color 'bad'",
      "theme 'broken' color 'muted'",
      "theme 'broken' group 'Bar'.fg",
      "theme 'broken' group 'Bar'.bold",
    ] {
      assert!(
        warnings.iter().any(|warning| warning.contains(expected)),
        "missing warning for {expected}: {warnings:?}"
      );
    }
    let style = config.lua.resolve_style("Bar");
    assert_eq!(style.fg, Some(Color::Rgb(205, 214, 244)));
    assert_eq!(style.bg, Some(Color::Rgb(30, 30, 46)));
    assert!(!style.add_modifier.contains(Modifier::BOLD));
  }

  #[test]
  fn embedded_input_submits_prefilled_text_and_nil_on_escape() {
    use crossterm::event::{
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = load_config(
      r#"
        submitted = "unset"
        cmd.event.on("TabSelected", function()
          cmd.ui.input({ prompt = "Name:", value = "ab" }, function(value)
            submitted = value
          end)
        end)
      "#,
    )
    .expect("input callback config");
    let callback = config.lua.event_handlers("TabSelected").remove(0);

    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("open input");
    assert!(config.lua.focused_ui_captures_input());
    let (_, key_callback, handle) = config.lua.focused_ui_on_key().expect("input key callback");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
      )
      .expect("type into input");
    let (_, key_callback, handle) = config
      .lua
      .focused_ui_binding(parse_key_notation("<CR>").expect("submit key")[0])
      .expect("input submit binding");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
      )
      .expect("submit input");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("submitted")
        .expect("submitted value"),
      "abc"
    );

    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("reopen input");
    let (_, key_callback, handle) = config
      .lua
      .focused_ui_binding(parse_key_notation("<Esc>").expect("cancel key")[0])
      .expect("input cancel binding");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
      )
      .expect("cancel input");
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<Option<String>>("submitted")
        .expect("cancelled value")
        .is_none()
    );
  }

  #[test]
  fn embedded_input_adds_keys_overrides_duplicates_and_warns() {
    use crossterm::event::{
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        calls = {}
        submitted = "unset"
        cmd.event.on("TabSelected", function()
          cmd.ui.input({
            title = "Input",
            prompt = "Name:",
            keys = {
              { key = "<return>", action = function() table.insert(calls, "override") end, desc = "replace" },
              { key = "<C-y>", action = function() table.insert(calls, "extra") end, desc = "yank" },
              { key = "<C-n>", action = function() table.insert(calls, "hidden") end },
            },
          }, function(value) submitted = value end)
        end)
      "#,
    )
    .expect("input keys config");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("open input");
    assert_eq!(config.lua.take_warnings(), vec![
      "Duplicate UI key binding '<CR>'; later binding wins".to_owned()
    ]);

    let area = Rect::new(0, 0, 80, 10);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    let replace_position = contents
      .find("[<CR>] replace")
      .expect("overridden key keeps its legend position");
    let cancel_position = contents
      .find("[<Esc>] cancel")
      .expect("base cancel legend entry");
    assert!(replace_position < cancel_position, "legend follows first insertion order");
    assert!(contents.contains("[<C-y>] yank"));
    assert!(!contents.contains("[<C-n>]"), "undescribed key stays out of the legend");

    let (_, override_callback, handle) = config
      .lua
      .focused_ui_binding(parse_key_notation("<CR>").expect("submit key")[0])
      .expect("overridden submit binding");
    config
      .lua
      .invoke_ui_key_callback(
        &override_callback,
        handle,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
      )
      .expect("invoke overridden submit");
    let (_, extra_callback, handle) = config
      .lua
      .focused_ui_binding(parse_key_notation("<C-y>").expect("extra key")[0])
      .expect("additional input binding");
    config
      .lua
      .invoke_ui_key_callback(
        &extra_callback,
        handle,
        KeyEvent::new(KeyCode::Char('y'), KeyModifiers::CONTROL),
      )
      .expect("invoke additional binding");
    let (_, hidden_callback, handle) = config
      .lua
      .focused_ui_binding(parse_key_notation("<C-n>").expect("hidden key")[0])
      .expect("undescribed input binding");
    config
      .lua
      .invoke_ui_key_callback(
        &hidden_callback,
        handle,
        KeyEvent::new(KeyCode::Char('n'), KeyModifiers::CONTROL),
      )
      .expect("invoke undescribed binding");

    let calls = config
      .lua
      .lua
      .globals()
      .get::<Table>("calls")
      .expect("recorded key calls")
      .sequence_values::<String>()
      .collect::<LuaResult<Vec<_>>>()
      .expect("collect key calls");
    assert_eq!(calls, vec!["override".to_owned(), "extra".to_owned(), "hidden".to_owned()]);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("submitted")
        .expect("submitted value"),
      "unset"
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn embedded_lua_picker_returns_selected_items_and_nil_on_escape() {
    use crossterm::event::{
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = load_config(
      r#"
        selected_item = "unset"
        cmd.event.on("TabSelected", function()
          cmd.ui.pick.item({"alpha", {label = "beta", value = 42}}, function(item)
            selected_item = item
          end)
        end)
      "#,
    )
    .expect("picker callback config");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("open picker");
    assert!(config.lua.focused_ui_captures_input());

    let (_, key_callback, handle) = config.lua.focused_ui_on_key().expect("picker key callback");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
      )
      .expect("move to beta");
    let (_, key_callback, handle) = config.lua.focused_ui_on_key().expect("picker key callback");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
      )
      .expect("select beta");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<i64>("selected_item")
        .expect("selected value"),
      42
    );

    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("open second picker");
    let (_, key_callback, handle) = config.lua.focused_ui_on_key().expect("picker key callback");
    config
      .lua
      .invoke_ui_key_callback(
        &key_callback,
        handle,
        KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
      )
      .expect("cancel picker");
    assert!(matches!(
      config
        .lua
        .lua
        .globals()
        .get::<Value>("selected_item")
        .expect("cancelled value"),
      Value::Nil,
    ));
  }

  #[test]
  fn item_picker_uses_the_initial_query() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config(
      r#"
        selected = "unset"
        cmd.event.on("TabSelected", function()
          cmd.ui.pick.item({"alpha", "beta", "gamma"}, function(item)
            selected = item
          end, { query = "be" })
        end)
      "#,
    )
    .expect("initial query picker config");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("open picker");

    let area = ratatui::layout::Rect::new(0, 0, 60, 12);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(contents.contains("> be"), "query should be prefilled: {contents}");
    assert!(contents.contains("beta"), "matching item should be visible: {contents}");
    assert!(!contents.contains("alpha"), "non-matching item should be hidden: {contents}");
    assert!(!contents.contains("gamma"), "non-matching item should be hidden: {contents}");

    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected")
        .expect("selected item"),
      "beta"
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn user_config_can_overload_the_embedded_picker_default() {
    let config = load_config(
      r#"
        selected = nil
        local default_pick_item = cmd.ui.pick.item
        cmd.ui.pick.item = function(items, callback)
          assert(default_pick_item ~= nil)
          custom_picker_called = true
          callback(items[1])
        end
        cmd.event.on("TabSelected", function()
          cmd.ui.pick.item({"custom"}, function(item) selected = item end)
        end)
      "#,
    )
    .expect("config overriding cmd.ui.pick.item");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent {
        name: "TabSelected".to_owned(),
        ..AppEvent::default()
      })
      .expect("invoke custom picker call");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("selected")
        .expect("selected value"),
      "custom"
    );
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("custom_picker_called")
        .expect("custom picker was called")
    );
    assert!(config.lua.focused_ui().is_none());
  }

  #[test]
  fn user_config_can_overload_the_embedded_notification_default() {
    let config = load_config(
      r#"
        cmd.ui.notify = function(content, options)
          replacement_called = content .. ":" .. options.level
        end
        cmd.ui.notify("Message", { level = "warn" })
      "#,
    )
    .expect("config overriding cmd.ui.notify");
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<String>("replacement_called")
        .expect("replacement notification implementation was called"),
      "Message:warn"
    );
  }

  #[test]
  fn notification_rejects_arbitrary_tables_instead_of_treating_them_as_ui_nodes() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config(
      r#"
        local modal = cmd.ui.create({
          type = "modal",
          content = cmd.ui.text({ text = "Notify validation" }),
          visible = true,
          on_key = function(_, key) cmd.ui.notify(key) end,
        })
      "#,
    )
    .expect("notification validation config");
    let (_, callback, handle) = config
      .lua
      .focused_ui_on_key()
      .expect("modal on_key callback");
    let error = config
      .lua
      .invoke_ui_key_callback(
        &callback,
        handle,
        crossterm::event::KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
      )
      .expect_err("a key event table is not a UI node");
    assert!(
      error
        .to_string()
        .contains("notification content must be a string or UI node")
    );
  }

  #[test]
  fn notification_history_keeps_only_the_last_100_string_messages() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        opt.notify = { durations = { info = 1, err = 1 } }
        local node = cmd.ui.text({ text = "Node notification" })
        for index = 1, 101 do
          cmd.ui.notify("Message " .. index)
        end
        cmd.ui.notify(node, { level = "err" })
        collectgarbage("collect")
        cmd.ui.show_notifications()
      "#,
    )
    .expect("notification history config");
    config
      .lua
      .expire_ui_toasts(std::time::Instant::now() + Duration::from_secs(1));

    let render = |config: &AppConfig| {
      let area = Rect::new(0, 0, 60, 20);
      let mut buffer = Buffer::empty(area);
      config.lua.render_ui_elements(area, &mut buffer);
      buffer
        .content
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>()
    };
    let newest = render(&config);
    assert!(newest.contains("Message 101"));
    assert!(!newest.contains("Node notification"));

    for _ in 0..99 {
      invoke_focused_key(&config, KeyCode::Up, KeyModifiers::NONE);
    }
    let oldest = render(&config);
    assert!(oldest.contains("Message 2"));
    assert!(!oldest.contains("Message 1"));
    assert!(!oldest.contains("Node notification"));

    invoke_focused_key(&config, KeyCode::Up, KeyModifiers::NONE);
    assert!(
      render(&config).contains("Message 2"),
      "history navigation should clamp at its oldest entry"
    );
  }

  #[test]
  fn default_notification_history_binding_uses_the_overridable_lua_viewer() {
    let source = format!(
      "{}\ncmd.ui.show_notifications = function() notification_viewer_overridden = true end",
      DEFAULT_CONFIG_SOURCE,
    );
    let config = load_config(&source).expect("overridden notification viewer config");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("tn").expect("notification history key"))
      .expect("default notification history keybinding");

    config
      .lua
      .invoke_key_callback(&binding)
      .expect("invoke custom notification viewer");
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("notification_viewer_overridden")
        .expect("custom notification viewer was called")
    );
  }

  #[test]
  fn recoverable_errors_use_the_overridable_error_notification() {
    let config = load_config(
      r#"
        reported_errors = {}
        cmd.ui.notify = function(message, options)
          table.insert(reported_errors, message .. ":" .. options.level)
        end
      "#,
    )
    .expect("custom error notification config");

    assert!(
      config
        .lua
        .notify_error("UI callback failed")
        .expect("report recoverable error")
        .is_empty()
    );
    assert_eq!(
      config
        .lua
        .lua
        .globals()
        .get::<Table>("reported_errors")
        .expect("error notification history")
        .sequence_values::<String>()
        .collect::<LuaResult<Vec<_>>>()
        .expect("collect reported errors"),
      ["UI callback failed:err"]
    );
  }

  #[test]
  fn built_in_session_picker_uses_the_overloadable_item_picker() {
    let config = load_config(
      r#"
        picker_called = false
        cmd.ui.pick.item = function(items, callback)
          picker_called = true
          callback(items[2].value)
        end
      "#,
    )
    .expect("custom picker config");
    config.lua.set_session_summaries(&[
      HeadlessSession {
        id: "1".to_owned(),
        name: "one".to_owned(),
        workspaces: 1,
        tabs: 1,
      },
      HeadlessSession {
        id: "2".to_owned(),
        name: "two".to_owned(),
        workspaces: 1,
        tabs: 1,
      },
    ]);
    assert_eq!(
      config
        .lua
        .open_session_picker(None, None)
        .expect("invoke custom Session picker"),
      vec![RuntimeCommand::SwitchSessionById(2)]
    );
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("picker_called")
        .expect("picker called")
    );
  }

  #[test]
  fn session_list_returns_summaries_supplied_by_the_client() {
    let config = load_config("").expect("empty config");
    config.lua.set_session_summaries(&[
      HeadlessSession {
        id: "7".to_owned(),
        name: "work".to_owned(),
        workspaces: 2,
        tabs: 3,
      },
      HeadlessSession {
        id: "8".to_owned(),
        name: "personal".to_owned(),
        workspaces: 1,
        tabs: 1,
      },
    ]);
    assert_eq!(
      config
        .lua
        .lua
        .load("return cmd.session.list()[1].name .. ',' .. cmd.session.list()[2].name")
        .eval::<String>()
        .expect("list Sessions"),
      "work,personal"
    );
  }

  #[test]
  fn session_picker_uses_server_sessions_when_cache_is_empty() {
    let _spawn_guard = crate::shell::test_spawn_lock();
    let endpoint = crate::transport::Endpoint::try_new(Some(&format!(
      "session-list-runtime-test-{}",
      std::process::id()
    )))
    .expect("test endpoint");
    let server_endpoint = endpoint.clone();
    let server = std::thread::spawn(move || {
      crate::server::run(server_endpoint).expect("server loop");
    });
    for _ in 0..100 {
      if crate::transport::connect(&endpoint).is_ok() {
        break;
      }
      std::thread::sleep(std::time::Duration::from_millis(10));
    }
    crate::headless::run(
      endpoint.clone(),
      crate::headless::ScriptInput::Source(
        "cmd.session.create({ name = 'runtime-list' })".to_owned(),
      ),
      &[],
      std::env::current_dir().expect("current directory"),
    )
    .expect("create runtime Session");

    let config = load_config(
      r#"
        picker_labels = {}
        cmd.ui.pick.item = function(items, _)
          for _, item in ipairs(items) do
            table.insert(picker_labels, item.label)
          end
        end
      "#,
    )
    .expect("picker config");
    config.lua.set_server_endpoint(Some(endpoint.clone()));
    config
      .lua
      .open_session_picker(None, None)
      .expect("open Session picker");
    let labels = config
      .lua
      .lua
      .globals()
      .get::<Table>("picker_labels")
      .expect("recorded picker labels")
      .sequence_values::<String>()
      .collect::<LuaResult<Vec<_>>>()
      .expect("collect picker labels");
    assert_eq!(labels, vec!["runtime-list".to_owned()]);

    crate::headless::run(
      endpoint,
      crate::headless::ScriptInput::Source("cmd.server.stop()".to_owned()),
      &[],
      std::env::current_dir().expect("current directory"),
    )
    .expect("stop test Server");
    server.join().expect("Server stops cleanly");
  }

  #[test]
  fn lua_marks_the_previous_tab_and_workspace() {
    let config = load_config("").expect("empty config");
    let mut snapshot = snapshot_with_tabs(&[1, 2]);
    let session = snapshot.session.as_mut().expect("session snapshot");
    session.workspaces[0].active_tab_id = 1;
    session.workspaces[0].previous_tab_id = Some(2);
    snapshot.tabs = [1, 2]
      .into_iter()
      .enumerate()
      .map(|(position, id)| TabSnapshot {
        id,
        name: id.to_string(),
        index: position + 1,
        process: None,
        directory: None,
        selected: id == 1,
        previous: id == 2,
        exit_code: None,
        program_status: None,
      })
      .collect();
    config.lua.sync_state(&snapshot).expect("sync snapshot");

    let tabs: Table = config.lua.globals.get("tabs").expect("tabs");
    let previous: bool = tabs
      .get::<Table>(2)
      .expect("tab 2")
      .get("previous")
      .expect("flag");
    assert!(previous);
    let current: bool = tabs
      .get::<Table>(1)
      .expect("tab 1")
      .get("previous")
      .expect("flag");
    assert!(!current);
    let workspace: Table = config
      .lua
      .globals
      .get("active_workspace")
      .expect("workspace");
    let workspace_tabs: Table = workspace.get("tabs").expect("workspace tabs");
    let tab_two: Table = workspace_tabs.get(2).expect("workspace tab 2");
    assert!(tab_two.get::<bool>("previous").expect("flag"));
    assert!(!workspace.get::<bool>("previous").expect("workspace flag"));
  }

  #[test]
  fn lua_receives_server_authoritative_session_and_workspace_state() {
    let config = load_config(
            "cmd.event.on('TabSelected', function()\n  assert(g.session.number == '9')\n  assert(g.active_workspace.name == 'project')\n  assert(g.active_workspace.tabs[1].selected)\n  assert(g.active_workspace.tabs[1].name == '2')\n  cmd.tab.next()\n  cmd.workspace.next()\nend)",
        )
        .expect("session-aware callback config");
    let mut state = snapshot();
    state.session = Some(zmux::protocol::SessionSnapshot {
      id: 1,
      number: "9".to_owned(),
      active_workspace_id: 4,
      previous_workspace_id: None,
      workspaces: vec![
        zmux::protocol::WorkspaceSnapshot {
          id: 4,
          name: "project".to_owned(),
          explicit_name: None,
          working_directory: "/work/project".into(),
          tabs: vec![zmux::protocol::TabSnapshot {
            id: 20,
            name: "2".to_owned(),
            index: 1,
            process: Some("shell-two".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          }],
          active_tab_id: 20,
          previous_tab_id: None,
        },
        zmux::protocol::WorkspaceSnapshot {
          id: 8,
          name: "other".to_owned(),
          explicit_name: None,
          working_directory: "/work/other".into(),
          tabs: vec![zmux::protocol::TabSnapshot {
            id: 30,
            name: "1".to_owned(),
            index: 1,
            process: Some("shell-one".to_owned()),
            directory: None,
            exit_code: None,
            program_status: None,
          }],
          active_tab_id: 30,
          previous_tab_id: None,
        },
      ],
    });
    config.lua.sync_state(&state).expect("sync Session state");
    let callbacks = config.lua.event_handlers("TabSelected");
    let commands = config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("invoke Session-aware callback");

    assert_eq!(commands, vec![RuntimeCommand::SelectTab(1), RuntimeCommand::SelectWorkspace(8)]);
  }

  #[test]
  fn previous_navigation_helpers_wrap_from_first_to_last() {
    let config = load_config(
      "cmd.event.on('TabSelected', function()\n  cmd.tab.previous()\n  cmd.workspace.previous()\nend)",
    )
    .expect("navigation callbacks");
    let mut state = snapshot();
    state.active_tab = Some(0);
    state.tabs[0].selected = true;
    state.tabs[1].selected = false;
    let workspace = |id, name: &str, tab_id| zmux::protocol::WorkspaceSnapshot {
      id,
      name: name.to_owned(),
      explicit_name: None,
      working_directory: format!("/work/{name}").into(),
      tabs: vec![zmux::protocol::TabSnapshot {
        id: tab_id,
        name: "1".to_owned(),
        index: 1,
        process: Some("shell".to_owned()),
        directory: None,
        exit_code: None,
        program_status: None,
      }],
      active_tab_id: tab_id,
      previous_tab_id: None,
    };
    state.session = Some(zmux::protocol::SessionSnapshot {
      id: 1,
      number: "9".to_owned(),
      active_workspace_id: 4,
      previous_workspace_id: None,
      workspaces: vec![workspace(4, "first", 40), workspace(8, "last", 80)],
    });
    config.lua.sync_state(&state).expect("sync Session state");
    let callbacks = config.lua.event_handlers("TabSelected");
    let commands = config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("invoke previous navigation callbacks");

    assert_eq!(commands, vec![RuntimeCommand::SelectTab(2), RuntimeCommand::SelectWorkspace(8)]);
  }

  #[test]
  fn default_workspace_bindings_call_overridable_lua_ui_functions() {
    let source = format!(
      "{}\ncmd.workspace.ui.create = function() workspace_create_overridden = true end\ncmd.workspace.ui.edit = function() workspace_edit_overridden = true end",
      DEFAULT_CONFIG_SOURCE,
    );
    let config = load_config(&source).expect("default Workspace bindings with overrides");

    for (sequence, global) in
      [("wc", "workspace_create_overridden"), ("we", "workspace_edit_overridden")]
    {
      let binding = config
        .keymap
        .binding_for(&parse_key_notation(sequence).expect("Workspace key sequence"))
        .expect("default Workspace binding");
      assert!(
        config
          .lua
          .invoke_key_callback(&binding)
          .expect("invoke binding")
          .is_empty()
      );
      assert!(
        config
          .lua
          .lua
          .globals()
          .get::<bool>(global)
          .expect("override called")
      );
    }
    assert!(load_config(DEFAULT_CONFIG_SOURCE).is_ok());
  }

  #[test]
  fn opening_workspace_editor_twice_reuses_one_visible_dialog() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config("cmd.key.bind('we', function() cmd.workspace.ui.edit() end)")
      .expect("Workspace edit binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "frontend".to_owned(),
        explicit_name: None,
        working_directory: "/work/frontend".into(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("Workspace edit key"))
      .expect("Workspace edit binding");

    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open editor");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open editor again");
    assert!(config.lua.focused_ui_captures_input());
    invoke_focused_key(&config, KeyCode::Esc, KeyModifiers::NONE);

    assert!(
      config.lua.focused_ui().is_none(),
      "one Escape should close the single Workspace editor"
    );
  }

  #[test]
  fn workspace_editor_regains_focus_after_repeated_directory_selection() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let directory = std::env::temp_dir().join(format!(
      "zmux-workspace-focus-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let child_directory = directory.join("child");
    std::fs::create_dir_all(&child_directory).expect("create Workspace focus directory");
    let config = load_config("cmd.key.bind('we', function() cmd.workspace.ui.edit() end)")
      .expect("Workspace edit binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "project".to_owned(),
        explicit_name: None,
        working_directory: directory.clone(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("Workspace edit key"))
      .expect("Workspace edit binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open editor");
    let editor_id = config
      .lua
      .focused_ui()
      .expect("Workspace editor is focused");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("reopen editor");
    assert_eq!(
      config.lua.focused_ui(),
      Some(editor_id),
      "reopening the editor should not replace its focused Modal"
    );

    invoke_focused_key(&config, KeyCode::Char('e'), KeyModifiers::NONE);
    for character in "child".chars() {
      invoke_focused_key(&config, KeyCode::Char(character), KeyModifiers::NONE);
    }
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config.lua.focused_ui(),
      Some(editor_id),
      "directory navigation should return focus to the same editor"
    );

    invoke_focused_key(&config, KeyCode::Char('e'), KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    assert_eq!(
      config.lua.focused_ui(),
      Some(editor_id),
      "a second directory selection should still return focus to the editor"
    );
    invoke_focused_key(&config, KeyCode::Esc, KeyModifiers::NONE);
    assert!(config.lua.focused_ui().is_none());

    std::fs::remove_dir_all(directory).expect("remove Workspace focus directory");
  }

  #[test]
  fn workspace_name_input_is_visually_distinct_while_editing() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
      style::Modifier,
    };

    let config = load_config("cmd.key.bind('we', function() cmd.workspace.ui.edit() end)")
      .expect("Workspace edit binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "frontend".to_owned(),
        explicit_name: Some("frontend".to_owned()),
        working_directory: "/work/frontend".into(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("Workspace edit key"))
      .expect("Workspace edit binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open editor");
    invoke_focused_key(&config, KeyCode::Tab, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Char('e'), KeyModifiers::NONE);

    let area = Rect::new(0, 0, 60, 16);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let caret = buffer
      .content
      .iter()
      .find(|cell| cell.symbol() == "▏")
      .expect("name input caret is visible");

    assert!(
      caret.style().add_modifier.contains(Modifier::REVERSED),
      "editing the name should invert the input style"
    );
  }

  #[test]
  fn workspace_edit_dialog_submits_blank_name_as_keep_existing() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config("cmd.key.bind('we', function() cmd.workspace.ui.edit() end)")
      .expect("Workspace edit binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "frontend".to_owned(),
        explicit_name: Some("frontend".to_owned()),
        working_directory: "/work/frontend".into(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("Workspace edit key"))
      .expect("Workspace edit binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open edit dialog");

    invoke_focused_key(&config, KeyCode::Tab, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Char('e'), KeyModifiers::NONE);
    for _ in 0.."frontend".chars().count() {
      invoke_focused_key(&config, KeyCode::Backspace, KeyModifiers::NONE);
    }
    let commands = invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);

    assert_eq!(commands, vec![
      RuntimeCommand::UpdateWorkspace {
        id: Some(42),
        working_directory: "/work/frontend".into(),
        name: None,
      },
      RuntimeCommand::Redraw,
    ]);
  }

  #[test]
  fn workspace_edit_uses_directory_picker_and_keeps_derived_name() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let directory = std::env::temp_dir().join(format!(
      "zmux-workspace-edit-test-{}-{}",
      std::process::id(),
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock after epoch")
        .as_nanos(),
    ));
    let child_directory = directory.join("child");
    std::fs::create_dir_all(&child_directory).expect("create Workspace test directory");
    let source = "cmd.key.bind('we', function() cmd.workspace.ui.edit() end)";
    let config = load_config(source).expect("Workspace edit binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "project".to_owned(),
        explicit_name: None,
        working_directory: directory.clone(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("Workspace edit key"))
      .expect("Workspace edit binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open edit dialog");

    invoke_focused_key(&config, KeyCode::Char('e'), KeyModifiers::NONE);
    for character in "child".chars() {
      invoke_focused_key(&config, KeyCode::Char(character), KeyModifiers::NONE);
    }
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);
    let commands = invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);

    assert_eq!(commands[0], RuntimeCommand::UpdateWorkspace {
      id: Some(42),
      working_directory: child_directory.clone(),
      name: None,
    });
    std::fs::remove_dir_all(directory).expect("remove Workspace test directory");
  }

  #[test]
  fn workspace_edit_inserts_shifted_text_but_not_control_commands() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config("cmd.key.bind('we', function() cmd.workspace.ui.edit() end)")
      .expect("Workspace edit binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "frontend".to_owned(),
        explicit_name: None,
        working_directory: "/work/frontend".into(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("Workspace edit key"))
      .expect("Workspace edit binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open edit dialog");

    invoke_focused_key(&config, KeyCode::Tab, KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Char('e'), KeyModifiers::NONE);
    invoke_focused_key(&config, KeyCode::Char('-'), KeyModifiers::SHIFT);
    invoke_focused_key(&config, KeyCode::Char('i'), KeyModifiers::CONTROL);
    let commands = invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);

    assert_eq!(commands[0], RuntimeCommand::UpdateWorkspace {
      id: Some(42),
      working_directory: "/work/frontend".into(),
      name: Some("_".to_owned()),
    });
  }

  #[test]
  fn workspace_create_dialog_submits_automatic_name_and_active_directory() {
    use crossterm::event::{
      KeyCode,
      KeyModifiers,
    };

    let config = load_config("cmd.key.bind('wc', function() cmd.workspace.ui.create() end)")
      .expect("Workspace create binding");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 42,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 42,
        name: "frontend".to_owned(),
        explicit_name: None,
        working_directory: "/work/frontend".into(),
        tabs: Vec::new(),
        active_tab_id: 0,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");
    let binding = config
      .keymap
      .binding_for(&parse_key_notation("wc").expect("Workspace create key"))
      .expect("Workspace create binding");
    config
      .lua
      .invoke_key_callback(&binding)
      .expect("open create dialog");

    let commands = invoke_focused_key(&config, KeyCode::Enter, KeyModifiers::NONE);

    assert_eq!(commands, vec![
      RuntimeCommand::CreateWorkspace {
        session_id: None,
        working_directory: "/work/frontend".into(),
        name: None,
        focus: true,
        callback: None,
      },
      RuntimeCommand::Redraw,
    ]);
  }

  #[test]
  fn workspace_operations_queue_server_mutations() {
    let config = load_config(
      r#"
        assert(cmd.workspace.edit == nil)
        cmd.key.bind("wc", function()
          cmd.workspace.create({ working_directory = "/work/new" })
        end)
        cmd.key.bind("we", function()
          cmd.workspace.update({ id = 42,
            working_directory = "/work/changed",
            name = "renamed",
          })
        end)
      "#,
    )
    .expect("Workspace operations");

    let create = config
      .keymap
      .binding_for(&parse_key_notation("wc").expect("create key"))
      .expect("create binding");
    assert_eq!(
      config
        .lua
        .invoke_key_callback(&create)
        .expect("invoke create"),
      vec![RuntimeCommand::CreateWorkspace {
        session_id: None,
        working_directory: "/work/new".into(),
        name: None,
        focus: true,
        callback: None,
      }]
    );

    let update = config
      .keymap
      .binding_for(&parse_key_notation("we").expect("update key"))
      .expect("update binding");
    assert_eq!(
      config
        .lua
        .invoke_key_callback(&update)
        .expect("invoke update"),
      vec![RuntimeCommand::UpdateWorkspace {
        id: Some(42),
        working_directory: "/work/changed".into(),
        name: Some("renamed".to_owned()),
      }]
    );
  }

  #[test]
  fn session_create_command_uses_options_and_active_workspace_defaults() {
    let config = load_config(
      r#"
        cmd.key.bind("sc", function()
          cmd.session.create({
            name = "review",
            working_directory = "/work/review",
            workspace_name = "main",
          })
        end)
        cmd.key.bind("sn", function() cmd.session.create() end)
      "#,
    )
    .expect("Session create bindings");
    let mut state = snapshot();
    state.session = Some(SessionSnapshot {
      id: 1,
      number: "project".to_owned(),
      active_workspace_id: 4,
      previous_workspace_id: None,
      workspaces: vec![zmux::protocol::WorkspaceSnapshot {
        id: 4,
        name: "project".to_owned(),
        explicit_name: None,
        working_directory: "/work/project".into(),
        tabs: vec![zmux::protocol::TabSnapshot {
          id: 10,
          name: "1".to_owned(),
          index: 1,
          process: Some("shell".to_owned()),
          directory: None,
          exit_code: None,
          program_status: None,
        }],
        active_tab_id: 10,
        previous_tab_id: None,
      }],
    });
    config
      .lua
      .sync_state(&state)
      .expect("sync active Workspace");

    let explicit = config
      .keymap
      .binding_for(&parse_key_notation("sc").expect("explicit create sequence"))
      .expect("explicit create binding");
    assert_eq!(
      config
        .lua
        .invoke_key_callback(&explicit)
        .expect("invoke explicit create"),
      vec![RuntimeCommand::CreateSession {
        name: Some("review".to_owned()),
        working_directory: "/work/review".into(),
        workspace_name: Some("main".to_owned()),
        callback: None,
      }]
    );

    let automatic = config
      .keymap
      .binding_for(&parse_key_notation("sn").expect("automatic create sequence"))
      .expect("automatic create binding");
    assert_eq!(
      config
        .lua
        .invoke_key_callback(&automatic)
        .expect("invoke automatic create"),
      vec![RuntimeCommand::CreateSession {
        name: None,
        working_directory: "/work/project".into(),
        workspace_name: None,
        callback: None,
      }]
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn callbacks_can_be_bound_unbound_and_invoked() {
    let config = load_config(
            "cmd.key.bind('tw', function() cmd.tab.remove() end, { desc = 'Close focused tab' })\ncmd.key.bind('x', function() cmd.tab.next() end)\ncmd.key.bind('x', nil)",
        )
        .expect("callback bindings");
    assert_eq!(config.keymap.binding_count(), 1);
    let callback = config
      .keymap
      .binding_for(&parse_key_notation("tw").expect("sequence"))
      .expect("bound callback");
    assert_eq!(config.lua.invoke_key_callback(&callback).expect("invoke"), vec![
      RuntimeCommand::CloseTab { id: None }
    ]);
    assert!(
      config
        .keymap
        .binding_for(&parse_key_notation("x").expect("key"))
        .is_none()
    );
    assert!(load_config("cmd.key.bind('q', 'quit')").is_err());
    assert!(load_config("cmd.key.bind('<Esc>', function() end)").is_err());
    assert!(load_config("cmd.key.bind('a<Esc>', function() end)").is_err());
  }

  #[test]
  fn key_bindings_can_request_a_manual_config_reload() {
    let config = load_config(
      "cmd.key.bind('r', function() cmd.config.reload() end, { desc = 'Reload config' })",
    )
    .expect("config reload binding");
    let callback = config
      .keymap
      .binding_for(&parse_key_notation("r").expect("reload key"))
      .expect("reload binding");

    assert_eq!(
      config
        .lua
        .invoke_key_callback(&callback)
        .expect("invoke reload binding"),
      vec![RuntimeCommand::ReloadConfig]
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn lua_remains_usable_after_a_key_callback_errors() {
    let config = load_config(
      "cmd.key.bind('x', function() error('expected callback failure') end)\ncmd.key.bind('y', function() cmd.tab.remove() end)",
    )
    .expect("callback bindings");
    let failed = config
      .keymap
      .binding_for(&parse_key_notation("x").expect("key"))
      .expect("failing callback");
    let successful = config
      .keymap
      .binding_for(&parse_key_notation("y").expect("key"))
      .expect("successful callback");

    assert!(config.lua.invoke_key_callback(&failed).is_err());
    assert_eq!(
      config
        .lua
        .invoke_key_callback(&successful)
        .expect("invoke later callback"),
      vec![RuntimeCommand::CloseTab { id: None }]
    );
  }

  // Developer approved: do not remove.
  #[test]
  fn configured_keybinds_list_effective_sequences_and_descriptions_in_order() {
    let config = load_config(
      "cmd.key.bind('z', function() end, { desc = 'Last' })\ncmd.key.bind('tw', function() end, { desc = 'Close tab' })\ncmd.key.bind('a', function() end)\ncmd.key.bind('z', nil)\ncmd.key.bind('z', function() end, { desc = 'Replaced' })",
    )
    .expect("valid keybind config");

    assert_eq!(config.keymap.entries(), vec![
      ("a".to_owned(), None),
      ("tw".to_owned(), Some("Close tab".to_owned())),
      ("z".to_owned(), Some("Replaced".to_owned())),
    ]);
  }

  #[test]
  fn live_reload_is_disabled_by_default_and_requires_a_boolean() {
    let config = load_config("").expect("default config");
    assert!(!config.live_reload);

    let config = load_config("opt.live_reload = true").expect("live reload enabled");
    assert!(config.live_reload);
    assert!(load_config("opt.live_reload = 'yes'").is_err());
  }

  // Developer approved: do not remove.
  #[test]
  fn key_options_use_neovim_notation_and_validate_timeout() {
    let config = load_config("").expect("valid defaults");
    assert_eq!(config.cursor_shape, CursorShape::Block);
    assert_eq!(config.default_shell, None);
    assert_eq!(config.prefix_key, normalize_prefix_key("<C-Space>").expect("prefix"));
    assert_eq!(config.sequence_timeout, Duration::from_millis(700));
    assert_eq!(
      load_config("opt.default_shell = '/usr/bin/fish'")
        .expect("configured default shell")
        .default_shell,
      Some(std::path::PathBuf::from("/usr/bin/fish"))
    );
    assert!(load_config("opt.cursor_shape = 'circle'").is_err());
    assert_eq!(config.set_clipboard, ClipboardMode::Both);
    assert_eq!(
      load_config("opt.set_clipboard = 'external'")
        .expect("external clipboard")
        .set_clipboard,
      ClipboardMode::Osc52
    );
    assert_eq!(
      load_config("opt.set_clipboard = 'off'")
        .expect("system clipboard")
        .set_clipboard,
      ClipboardMode::System
    );
    assert!(load_config("opt.set_clipboard = 'bogus'").is_err());
    assert_eq!(config.get_clipboard, GetClipboardMode::Both);
    assert_eq!(
      load_config("opt.get_clipboard = 'buffer'")
        .expect("buffer clipboard")
        .get_clipboard,
      GetClipboardMode::Buffer
    );
    assert_eq!(
      load_config("opt.get_clipboard = 'off'")
        .expect("disabled clipboard")
        .get_clipboard,
      GetClipboardMode::Off
    );
    assert!(load_config("opt.get_clipboard = 'bogus'").is_err());
    assert_eq!(
      load_config("opt.sequence_timeout_ms = 0")
        .expect("infinite sequence timeout is supported")
        .sequence_timeout,
      Duration::ZERO
    );
    assert!(load_config("opt.prefix_key = 'ctrl-space'").is_err());
    assert!(load_config("opt.prefix_key = 'tw'").is_err());
  }

  // Developer approved: do not remove.
  #[test]
  fn runtime_commands_cannot_be_called_during_config_loading() {
    assert!(load_config("cmd.tab.focus(1)").is_err());
  }

  #[test]
  fn runtime_callbacks_can_construct_and_render_ui_elements() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local dialog
        cmd.event.on("TabSelected", function()
          if dialog then
            collectgarbage("collect")
            collectgarbage("collect")
          else
            local text = cmd.ui.text({ text = "Runtime" })
            local row = cmd.ui.row({ text })
            local content = cmd.ui.column({ row })
            dialog = cmd.ui.create({ type = "modal", content = content, visible = true })
            dialog.set("keys", {
              { key = "x", action = function(element) element.hide() end },
            })
          end
        end)
      "#,
    )
    .expect("config with runtime UI callback");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("construct UI in runtime callback");
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("collect unreferenced child handles while the Element owns them");
    assert!(
      commands
        .iter()
        .any(|command| *command == RuntimeCommand::Redraw)
    );
    assert!(config.lua.focused_ui_captures_input());
    let key = parse_key_notation("x").expect("direct UI key")[0];
    assert!(config.lua.focused_ui_binding(key).is_some());

    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    assert!(buffer.content.iter().any(|cell| cell.symbol() == "R"));
  }

  #[test]
  fn unreferenced_runtime_ui_elements_are_reclaimed_after_lua_collection() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local saved_text
        local collection_requested = false
        local reused_dialog
        cmd.event.on("TabSelected", function()
          if saved_text == nil then
            saved_text = cmd.ui.text({ text = "Kept" })
            local content = cmd.ui.column({ saved_text })
            cmd.ui.create({ type = "modal", content = content, visible = true })
          elseif not collection_requested then
            collectgarbage("collect")
            collectgarbage("collect")
            collection_requested = true
          else
            saved_text.set("text", "Reused")
            reused_dialog = cmd.ui.create({ type = "modal", content = saved_text, visible = true })
          end
        end)
      "#,
    )
    .expect("config with transient runtime UI");
    let callback = config.lua.event_handlers("TabSelected").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("create transient UI around a retained text node");
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("collect an Element after its handle becomes unreachable");
    assert_eq!(config.lua.focused_ui(), None);

    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    assert!(!buffer.content.iter().any(|cell| cell.symbol() == "K"));

    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("reuse a still-referenced node after its element is collected");
    assert!(config.lua.focused_ui().is_some());
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    assert!(buffer.content.iter().any(|cell| cell.symbol() == "R"));
  }

  #[test]
  fn ui_create_renders_modal_popover_bottom_panel_and_toast_elements() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let cases = [
      ("modal", "M", "width = 10, height = 5, border = 'none'", (15, 3)),
      ("popover", "P", "x = 2, y = 1, width = 8, height = 3, border = 'none'", (2, 1)),
      ("bottom_panel", "B", "height = 3, border = 'none'", (0, 9)),
      ("toast", "T", "duration = 5000, position = 'top_right', border = 'none'", (39, 0)),
    ];

    for (element_type, text, options, expected) in cases {
      let source = format!(
        "local content = cmd.ui.text({{ text = '{text}' }})\nlocal element = cmd.ui.create({{ type = '{element_type}', {options}, content = content }})\nelement.show()\nkeep_element = element"
      );
      let config =
        load_config(&source).unwrap_or_else(|error| panic!("create {element_type}: {error}"));
      let area = Rect::new(0, 0, 40, 12);
      let mut buffer = Buffer::empty(area);
      config.lua.render_ui_elements(area, &mut buffer);
      let rendered_at = buffer
        .content
        .iter()
        .position(|cell| cell.symbol() == text)
        .unwrap_or_else(|| panic!("{element_type} did not render content"));
      assert_eq!((rendered_at % 40, rendered_at / 40), expected, "{element_type}");
    }

    assert!(load_config(
      "local content = cmd.ui.text({ text = 'x' })\ncmd.ui.create({ type = 'unknown', content = content })"
    )
    .is_err());
  }

  #[test]
  fn notifications_render_with_inherited_styles_in_a_top_right_stack() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        opt.notify = { durations = { info = 5000 } }
        local custom = cmd.ui.row({ cmd.ui.text({ text = "Newest", style = { fg = "green" } }) })
        cmd.ui.notify("Older", { level = "info" })
        cmd.ui.notify(custom, { level = "err" })
        collectgarbage("collect")
      "#,
    )
    .expect("notification config");
    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);

    let newest = buffer
      .content
      .iter()
      .position(|cell| cell.symbol() == "N")
      .expect("newest notification content");
    let older = buffer
      .content
      .iter()
      .position(|cell| cell.symbol() == "O")
      .expect("older notification content");
    assert!(newest / 40 < older / 40, "newer notifications should be above older ones");
    assert_eq!(buffer.content[newest].style().fg, Some(Color::Green));
    assert_eq!(buffer.content[newest].style().bg, Some(Color::Reset));
    assert_eq!(buffer[(32, 0)].style().bg, Some(Color::Reset));
    assert_eq!(buffer.content[older].style().fg, Some(Color::Rgb(137, 180, 250)));
    assert_eq!(
      buffer[(0, 0)].style().bg,
      Some(Color::Reset),
      "the stack outside the toast windows is transparent"
    );
  }

  fn row_text(buffer: &ratatui::buffer::Buffer, y: u16, x_start: u16, x_end: u16) -> String {
    (x_start..x_end)
      .map(|x| buffer[(x, y)].symbol())
      .collect::<String>()
      .trim_end()
      .to_owned()
  }

  #[test]
  fn long_notifications_wrap_within_half_of_the_screen_width() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        cmd.ui.notify("alpha beta gamma delta epsilon zeta eta theta")
        collectgarbage("collect")
      "#,
    )
    .expect("long notification config");
    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);

    assert_eq!(row_text(&buffer, 0, 0, 20), "", "toast must stay in the right half");
    assert_eq!(row_text(&buffer, 1, 21, 39), "alpha beta gamma");
    assert_eq!(row_text(&buffer, 2, 21, 39), "delta epsilon zeta");
    assert_eq!(row_text(&buffer, 3, 21, 39), "eta theta");
  }

  #[test]
  fn unbreakable_notification_words_split_at_the_toast_width() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        cmd.ui.notify("abcdefghijklmnopqrstuvwxyz")
        collectgarbage("collect")
      "#,
    )
    .expect("unbreakable notification config");
    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);

    assert_eq!(row_text(&buffer, 1, 21, 39), "abcdefghijklmnopqr");
    assert_eq!(row_text(&buffer, 2, 21, 39), "stuvwxyz");
  }

  #[test]
  fn stacked_wrapped_notifications_do_not_overlap() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        cmd.ui.notify("Older words wrap onto several lines")
        cmd.ui.notify("Newer words wrap onto several lines too")
        collectgarbage("collect")
      "#,
    )
    .expect("stacked notification config");
    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);

    assert_eq!(row_text(&buffer, 1, 21, 39), "Newer words wrap");
    assert_eq!(row_text(&buffer, 2, 21, 39), "onto several lines");
    assert_eq!(row_text(&buffer, 3, 21, 39), "too");
    assert_eq!(row_text(&buffer, 6, 21, 39), "Older words wrap");
    assert_eq!(row_text(&buffer, 7, 21, 39), "onto several lines");
  }

  #[test]
  fn non_toast_text_is_clipped_rather_than_wrapped() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local content = cmd.ui.text({ text = "abcdefghijklmnop" })
        keep_modal = cmd.ui.create({ type = "modal", width = 10, height = 3, border = "none", visible = true, content = content })
      "#,
    )
    .expect("modal config");
    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);

    assert_eq!(row_text(&buffer, 4, 15, 25), "abcdefghij");
    assert_eq!(row_text(&buffer, 5, 15, 25), "");
  }

  #[test]
  fn notification_durations_fall_back_to_info_and_allow_call_overrides() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        opt.notify = { durations = { info = 100, warn = 200 } }
        cmd.ui.notify("Fallback", { level = "err" })
        cmd.ui.notify("Override", { level = "warn", duration = 5000 })
        collectgarbage("collect")
      "#,
    )
    .expect("notification duration config");
    assert!(
      config
        .lua
        .expire_ui_toasts(std::time::Instant::now() + Duration::from_secs(1))
    );

    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    assert!(!buffer.content.iter().any(|cell| cell.symbol() == "F"));
    assert!(buffer.content.iter().any(|cell| cell.symbol() == "O"));
  }

  #[test]
  fn toast_and_notification_default_backgrounds_use_terminal_reset() {
    let config = load_config(DEFAULT_CONFIG_SOURCE).expect("built-in config");
    for group in ["Notify.Background", "Notify.Border", "Toast.Background", "Toast.Border"] {
      assert_eq!(config.lua.resolve_style(group).bg, Some(Color::Reset), "{group}");
    }
  }

  #[test]
  fn generic_toasts_use_toast_theme_groups_by_default() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        cmd.style.create("Toast.Border", { fg = "red" })
        cmd.style.create("Toast.Background", { fg = "white", bg = "blue" })
        local content = cmd.ui.text({ text = "T" })
        keep_toast = cmd.ui.create({ type = "toast", content = content, visible = true })
      "#,
    )
    .expect("generic toast theme config");
    let area = Rect::new(0, 0, 40, 10);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);

    let content = buffer
      .content
      .iter()
      .position(|cell| cell.symbol() == "T")
      .expect("toast content");
    assert_eq!(buffer.content[content].style().fg, Some(Color::White));
    assert_eq!(buffer.content[content].style().bg, Some(Color::Blue));
    assert_eq!(buffer[(37, 0)].symbol(), "▛");
    assert_eq!(buffer[(37, 0)].style().fg, Some(Color::Red));
    assert_eq!(buffer[(37, 0)].style().bg, Some(Color::Blue));
  }

  #[test]
  fn modal_and_popover_clamp_to_small_nonzero_origin_areas() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    for specification in [
      "type = 'modal', width = 50, height = 30",
      "type = 'popover', x = 500, y = 300, width = 50, height = 30",
    ] {
      let source = format!(
        "local content = cmd.ui.text({{ text = 'X' }})\nlocal element = cmd.ui.create({{ {specification}, border = 'none', visible = true, content = content }})\nkeep_element = element"
      );
      let config = load_config(&source).expect("small-area overlay config");
      assert!(config.lua.focused_ui().is_some());
      let area = Rect::new(5, 7, 4, 2);
      let mut buffer = Buffer::empty(area);
      config.lua.render_ui_elements(area, &mut buffer);
      assert_eq!(buffer[(5, 7)].symbol(), "X", "{specification}");
    }
  }

  #[test]
  fn modal_dismissal_and_toast_expiration_update_retained_visibility() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local content = cmd.ui.text({ text = "Overlay" })
        local modal = cmd.ui.create({ type = "modal", content = content })
        modal.show()
        local toast_content = cmd.ui.text({ text = "Transient" })
        local toast = cmd.ui.create({ type = "toast", duration = 10, content = toast_content })
        toast.show()
        keep_elements = { modal, toast }
      "#,
    )
    .expect("modal and toast elements");
    assert!(config.lua.focused_ui().is_some());
    assert!(config.lua.focused_ui_captures_input());

    let area = Rect::new(0, 0, 40, 12);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    assert!(buffer.content.iter().any(|cell| cell.symbol() == "O"));
    assert!(buffer.content.iter().any(|cell| cell.symbol() == "T"));

    assert!(config.lua.dismiss_focused_ui());
    assert!(config.lua.focused_ui().is_none());
    assert!(
      config
        .lua
        .expire_ui_toasts(std::time::Instant::now() + Duration::from_secs(1))
    );
    assert!(
      !config
        .lua
        .expire_ui_toasts(std::time::Instant::now() + Duration::from_secs(2))
    );

    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    assert!(!buffer.content.iter().any(|cell| cell.symbol() == "O"));
    assert!(!buffer.content.iter().any(|cell| cell.symbol() == "T"));
  }

  #[test]
  fn dismissing_modal_restores_the_previously_focused_drawer() {
    let config = load_config(
      r#"
        local drawer_content = cmd.ui.text({ text = "Drawer" })
        local drawer = cmd.ui.create({ type = "drawer", content = drawer_content })
        drawer.show()
        drawer.focus()
        local modal_content = cmd.ui.text({ text = "Dialog" })
        local modal = cmd.ui.create({ type = "modal", content = modal_content })
        cmd.event.on("ClientLoaded", function()
          drawer.focus()
          modal.show()
        end)
      "#,
    )
    .expect("nested focus config");
    let drawer_id = config.lua.focused_ui().expect("focused Drawer");
    let callbacks = config.lua.event_handlers("ClientLoaded");
    config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("show modal over Drawer");
    assert_ne!(config.lua.focused_ui(), Some(drawer_id));
    assert!(config.lua.dismiss_focused_ui());
    assert_eq!(config.lua.focused_ui(), Some(drawer_id));
  }

  #[test]
  fn drawers_accept_ratatui_border_presets_and_reject_unknown_styles() {
    for border in [
      "none",
      "plain",
      "rounded",
      "double",
      "thick",
      "light_double_dashed",
      "heavy_double_dashed",
      "light_triple_dashed",
      "heavy_triple_dashed",
      "light_quadruple_dashed",
      "heavy_quadruple_dashed",
      "quadrant_inside",
      "quadrant_outside",
    ] {
      let source = format!(
        "local text = cmd.ui.text({{text = 'x'}})\ncmd.ui.create({{content = text, border = '{border}'}})"
      );
      load_config(&source).unwrap_or_else(|error| panic!("border preset {border}: {error}"));
    }
    assert!(
      load_config(
        "local text = cmd.ui.text({text = 'x'})\ncmd.ui.create({content = text, border = 'zigzag'})"
      )
      .is_err()
    );
  }

  #[test]
  fn retained_layouts_reject_ancestor_cycles_and_multiple_parents() {
    let cycle = load_config(
      r#"
        local child = cmd.ui.column({})
        local root = cmd.ui.column({ child })
        child.set("children", { root })
      "#,
    );
    assert!(cycle.is_err());

    let multiple_parents = load_config(
      r#"
        local node = cmd.ui.text({ text = "shared" })
        cmd.ui.column({ node })
        cmd.ui.row({ node })
      "#,
    );
    assert!(multiple_parents.is_err());
  }

  #[test]
  fn detached_child_handles_remain_mutable_and_can_be_reattached() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local detached = ui.text({ text = "Before" })
        local replacement = ui.text({ text = "Temporary" })
        local content = ui.column({ detached })
        local drawer = ui.create({ content = content, visible = true })
        cmd.event.on("ClientLoaded", function()
          content.set("children", { replacement })
          detached.set("text", "After detach")
          content.set("children", { detached })
        end)
      "#,
    )
    .expect("valid retained tree configuration");
    let callbacks = config.lua.event_handlers("ClientLoaded");
    let commands = config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("mutate and reattach detached node");
    assert_eq!(commands, vec![
      RuntimeCommand::Redraw,
      RuntimeCommand::Redraw,
      RuntimeCommand::Redraw,
    ]);

    let area = Rect::new(0, 0, 40, 10);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(contents.contains("After detach"));
    assert!(!contents.contains("Temporary"));
  }

  #[test]
  fn modal_key_legend_tracks_descriptions_and_key_replacements() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local modal = cmd.ui.create({
          type = "modal",
          title = "Actions",
          content = cmd.ui.text({ text = "Body" }),
          keys = {
            { key = "<C-t>", action = function() end, desc = "New tab" },
            { key = "q", action = function() end },
          },
          visible = true,
        })
        cmd.event.on("ClientLoaded", function()
          modal.set("keys", {
            { key = "q", action = function() end },
          })
        end)
      "#,
    )
    .expect("valid Modal key bindings");
    let area = Rect::new(0, 0, 40, 10);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(contents.contains("Body"));
    assert!(contents.contains("<C-t>"));
    assert!(contents.contains("New tab"));
    assert!(!contents.contains("[q]"), "keys without descriptions stay out of the legend");

    let callbacks = config.lua.event_handlers("ClientLoaded");
    assert_eq!(
      config
        .lua
        .invoke_event_handler(&callbacks[0], &AppEvent::default())
        .expect("replace Modal keys"),
      vec![RuntimeCommand::Redraw]
    );
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(contents.contains("Body"));
    assert!(!contents.contains("New tab"));
    assert!(!contents.contains("[q]"), "no legend remains when no keys have descriptions");
    assert!(
      config
        .lua
        .focused_ui_binding(parse_key_notation("q").expect("replacement direct key")[0])
        .is_some(),
      "replacement key actions stay active even without a legend"
    );

    assert!(
      load_config(
        r#"
        local modal = cmd.ui.create({
          type = "modal",
          content = cmd.ui.text({ text = "Body" }),
          keys = { q = function() end },
        })
      "#,
      )
      .is_err()
    );
  }

  #[test]
  fn retained_drawer_handles_mutate_nested_content_and_invoke_direct_keys() {
    use crossterm::event::{
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local status = ui.text({ text = "Idle" })
        local content = ui.column({ status })
        local drawer = ui.create({
          type = "drawer",
          side = "right",
          width = 16,
          title = "Tasks",
          border = "rounded",
          content = content,
          keys = {
            { key = "x", action = function(element, key)
              assert(key.key == "x")
              status.set("text", "Ready")
              element.set("title", "Updated")
            end },
          },
        })
        drawer.show()
        drawer.focus()
      "#,
    )
    .expect("valid retained UI configuration");
    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    let stroke = KeyStroke::from_crossterm(key).expect("convert direct key");
    let (_, callback, handle) = config
      .lua
      .focused_ui_binding(stroke)
      .expect("focused Drawer binding");
    assert_eq!(
      config
        .lua
        .invoke_ui_key_callback(&callback, handle, key)
        .expect("invoke Drawer binding"),
      vec![RuntimeCommand::Redraw, RuntimeCommand::Redraw]
    );

    let area = Rect::new(0, 0, 40, 10);
    let mut buffer = Buffer::empty(area);
    config.lua.render_ui_elements(area, &mut buffer);
    let contents = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(contents.contains("Updated"));
    assert!(contents.contains("Ready"));
    assert_eq!(
      buffer[(25, 1)].symbol(),
      "R",
      "fixed-width right drawer content starts inside its border"
    );
  }

  #[test]
  fn ui_elements_run_lifecycle_callbacks_for_state_transitions() {
    let config = load_config(
      r#"
        ui_lifecycle_events = {}
        local function record(name)
          return function() table.insert(ui_lifecycle_events, name) end
        end
        local drawer = cmd.ui.create({
          type = "drawer",
          content = cmd.ui.text({ text = "Lifecycle" }),
          on_show = record("show"),
          on_hide = record("hide"),
          on_focus = record("focus"),
          on_blur = record("blur"),
        })
        cmd.event.on("ClientLoaded", function()
          drawer.set("visible", true)
          drawer.focus()
          drawer.hide()
          drawer.toggle()
          drawer.focus()
          drawer.blur()
          drawer.set("visible", false)
        end)
      "#,
    )
    .expect("config with UI Element lifecycle callbacks");

    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("invoke UI Element lifecycle actions");
    let events = config
      .lua
      .lua
      .globals()
      .get::<Table>("ui_lifecycle_events")
      .expect("lifecycle event log")
      .sequence_values::<String>()
      .collect::<LuaResult<Vec<_>>>()
      .expect("collect lifecycle events");
    assert_eq!(events, ["show", "focus", "blur", "hide", "show", "focus", "blur", "hide"]);
  }

  #[test]
  fn initial_visibility_and_modal_focus_transitions_run_lifecycle_callbacks() {
    let config = load_config(
      r#"
        ui_lifecycle_events = {}
        local function record(name)
          return function() table.insert(ui_lifecycle_events, name) end
        end
        local drawer = cmd.ui.create({
          type = "drawer",
          content = cmd.ui.text({ text = "Drawer" }),
          visible = true,
          on_show = record("drawer show"),
          on_focus = record("drawer focus"),
          on_blur = record("drawer blur"),
        })
        drawer.focus()
        local modal = cmd.ui.create({
          type = "modal",
          content = cmd.ui.text({ text = "Modal" }),
          visible = true,
          on_show = record("modal show"),
          on_focus = record("modal focus"),
          on_blur = record("modal blur"),
          on_hide = record("modal hide"),
        })
        cmd.event.on("ClientLoaded", function() modal.hide() end)
      "#,
    )
    .expect("config with initially visible UI Elements");

    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("invoke modal hide transition");
    let events = config
      .lua
      .lua
      .globals()
      .get::<Table>("ui_lifecycle_events")
      .expect("lifecycle event log")
      .sequence_values::<String>()
      .collect::<LuaResult<Vec<_>>>()
      .expect("collect lifecycle events");
    assert_eq!(events, [
      "drawer show",
      "drawer focus",
      "drawer blur",
      "modal show",
      "modal focus",
      "modal blur",
      "modal hide",
      "drawer focus",
    ]);
  }

  #[test]
  fn lifecycle_callbacks_can_be_replaced_and_cleared_with_set() {
    let config = load_config(
      r#"
        ui_lifecycle_events = {}
        local drawer = cmd.ui.create({
          type = "drawer",
          content = cmd.ui.text({ text = "Lifecycle" }),
          on_show = function() table.insert(ui_lifecycle_events, "original") end,
          on_hide = function() table.insert(ui_lifecycle_events, "hide") end,
        })
        cmd.event.on("ClientLoaded", function()
          drawer.set("on_show", function() table.insert(ui_lifecycle_events, "replacement") end)
          drawer.show()
        end)
        cmd.event.on("TabSelected", function()
          drawer.set("on_show", nil)
          drawer.hide()
          drawer.show()
        end)
      "#,
    )
    .expect("config with mutable lifecycle callbacks");

    let callbacks = config.lua.event_handlers("ClientLoaded");
    config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("replace lifecycle callback");
    let callbacks = config.lua.event_handlers("TabSelected");
    config
      .lua
      .invoke_event_handler(&callbacks[0], &AppEvent::default())
      .expect("clear lifecycle callback");
    let events = config
      .lua
      .lua
      .globals()
      .get::<Table>("ui_lifecycle_events")
      .expect("lifecycle event log")
      .sequence_values::<String>()
      .collect::<LuaResult<Vec<_>>>()
      .expect("collect lifecycle events");
    assert_eq!(events, ["replacement", "hide"]);
  }

  #[test]
  fn toast_expiration_runs_hide_callbacks() {
    let config = load_config(
      r#"
        ui_lifecycle_events = {}
        retained_toast = cmd.ui.create({
          type = "toast",
          content = cmd.ui.text({ text = "Transient" }),
          duration = 10,
          visible = true,
          on_show = function() table.insert(ui_lifecycle_events, "show") end,
          on_hide = function()
            table.insert(ui_lifecycle_events, "hide")
            cmd.ui.redraw()
          end,
        })
      "#,
    )
    .expect("config with a lifecycle-aware Toast");

    assert!(
      config
        .lua
        .expire_ui_toasts(std::time::Instant::now() + Duration::from_secs(1))
    );
    assert_eq!(
      config
        .lua
        .flush_ui_lifecycle_callbacks()
        .expect("dispatch Toast lifecycle callbacks"),
      vec![RuntimeCommand::Redraw]
    );
    let events = config
      .lua
      .lua
      .globals()
      .get::<Table>("ui_lifecycle_events")
      .expect("lifecycle event log")
      .sequence_values::<String>()
      .collect::<LuaResult<Vec<_>>>()
      .expect("collect lifecycle events");
    assert_eq!(events, ["show", "hide"]);
  }

  #[test]
  fn focused_ui_fallback_key_and_paste_callbacks_are_mutable() {
    use crossterm::event::{
      KeyCode,
      KeyEvent,
      KeyModifiers,
    };

    let config = load_config(
      r#"
        local text = cmd.ui.text({ text = "Idle" })
        direct_key_called = false
        fallback_key_called = false
        local drawer = cmd.ui.create({
          type = "drawer",
          content = text,
          keys = {
            { key = "x", action = function() direct_key_called = true end },
          },
          on_key = function(_, key)
            fallback_key_called = true
            text.set("text", "Key " .. key.key)
          end,
          on_paste = function(_, pasted)
            text.set("text", "Paste " .. pasted)
          end,
        })
        drawer.focus()
        cmd.event.on("ClientLoaded", function() drawer.set("on_key", nil) end)
      "#,
    )
    .expect("config with focused input callbacks");
    let key = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::NONE);
    let stroke = KeyStroke::from_crossterm(key).expect("convert key");
    let (_, direct_callback, handle) = config
      .lua
      .focused_ui_binding(stroke)
      .expect("direct key binding");
    config
      .lua
      .invoke_ui_key_callback(&direct_callback, handle, key)
      .expect("invoke direct key binding");
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("direct_key_called")
        .expect("direct key")
    );
    assert!(
      !config
        .lua
        .lua
        .globals()
        .get::<bool>("fallback_key_called")
        .expect("fallback key")
    );

    let fallback_key = KeyEvent::new(KeyCode::Char('y'), KeyModifiers::NONE);
    let (_, key_callback, handle) = config
      .lua
      .focused_ui_on_key()
      .expect("fallback key callback");
    config
      .lua
      .invoke_ui_key_callback(&key_callback, handle, fallback_key)
      .expect("invoke fallback key callback");
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("fallback_key_called")
        .expect("fallback key")
    );

    let (_, paste_callback, handle) = config.lua.focused_ui_on_paste().expect("paste callback");
    assert_eq!(
      config
        .lua
        .invoke_ui_paste_callback(&paste_callback, handle, "hello")
        .expect("invoke paste callback"),
      vec![RuntimeCommand::Redraw]
    );

    let callback = config.lua.event_handlers("ClientLoaded").remove(0);
    config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("clear fallback key callback from event");
    assert!(config.lua.focused_ui_on_key().is_none());
  }

  #[test]
  fn ui_nodes_dispatch_embedded_application_event_callbacks() {
    let config = load_config(
      r#"
        local ui = cmd.ui
        local style = cmd.style
        local text = ui.text({
          text = "",
          events = {
            { { "LeaderModeChanged", "ClientLoaded" }, function(self, event)
              node_text_called = true
              self.set("text", global.leader_mode and "LEADER" or "")
            end },
          },
        })
        ui.align({
          content = text,
          events = {
            { { "LeaderModeChanged", "ClientLoaded" }, function(self, event)
              node_align_called = event.name == "LeaderModeChanged"
              self.set("style", style.ref(global.leader_mode and "Bar.LeaderActive" or "Bar.Leader"))
            end },
          },
        })
      "#,
    )
    .expect("UI node event callbacks should load");
    let leader_mode_changed = AppEvent {
      name: "LeaderModeChanged".to_owned(),
      ..AppEvent::default()
    };
    let client_loaded = AppEvent {
      name: "ClientLoaded".to_owned(),
      ..AppEvent::default()
    };
    let callbacks = config.lua.ui_node_event_handlers(&leader_mode_changed);
    assert_eq!(callbacks.len(), 2);
    assert_eq!(config.lua.ui_node_event_handlers(&client_loaded).len(), 2);
    let event = AppEvent {
      name: "LeaderModeChanged".to_owned(),
      active: Some(true),
      ..AppEvent::default()
    };
    config
      .lua
      .lua
      .globals()
      .get::<Table>("global")
      .expect("global state table")
      .set("leader_mode", true)
      .expect("set leader state for callback test");
    for (_, setter, callback) in callbacks {
      assert_eq!(
        config
          .lua
          .invoke_ui_node_event_handler(&setter, &callback, &event)
          .expect("invoke UI node event callback"),
        vec![RuntimeCommand::Redraw]
      );
    }
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("node_text_called")
        .expect("Text event callback")
    );
    assert!(
      config
        .lua
        .lua
        .globals()
        .get::<bool>("node_align_called")
        .expect("Align event callback")
    );
  }

  #[test]
  fn bars_accept_nested_slices_alignment_and_mutable_content() {
    let config = load_config(
      r#"
        local ui = cmd.ui
        local left = ui.text({ text = "Left" })
        local center = ui.align({
          content = ui.row({ ui.text({ text = "Center" }) }),
          horizontal = "center",
        })
        local right = ui.align({
          content = ui.text({ text = "Right" }),
          horizontal = "right",
        })
        local content = ui.slices({
          slices = 3,
          items = {
            { index = 1, width = 1, content = left },
            { index = 2, width = 1, content = center },
            { index = 3, width = 1, content = right },
          },
        })
        saved_mutable_bar = cmd.ui.create({
          type = "bar",
          position = "top",
          content = content,
          style = { fg = "white", bg = "blue", bold = true },
          visible = true,
        })
        saved_mutable_bar.set("content", ui.text({ text = "Replacement" }))
        saved_mutable_bar.set("style", { bg = "red" })
        saved_mutable_bar.set("visible", false)
        saved_mutable_bar.show()
      "#,
    )
    .expect("bar, slice, alignment, and mutable handle APIs should load");
    assert_eq!(config.lua.sync_options().expect("bar visibility").top_bars, 1);
    let area = ratatui::layout::Rect::new(0, 0, 20, 1);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, ratatui::layout::Rect::new(0, 1, 20, 0), &mut buffer);
    let rendered = buffer
      .content
      .iter()
      .map(|cell| cell.symbol())
      .collect::<String>();
    assert!(rendered.contains("Replacement"));
    assert_eq!(buffer[(0, 0)].style().bg, Some(Color::Red));
  }

  #[test]
  fn node_on_mouse_receives_the_topmost_hit_and_queues_its_commands() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local first = ui.text({ text = "A" })
        local second = ui.text({ text = "B" })
        first.set("on_mouse", function(node, event)
          if event.kind == "press" and event.button == "left" then
            node.set("text", "P")
            cmd.tab.focus({ index = 2 })
          end
        end)
        cmd.ui.create({
          type = "bar",
          position = "top",
          content = ui.slices({
            slices = 2,
            items = {
              { index = 1, width = 1, content = first },
              { index = 2, width = 1, content = second },
            },
          }),
          visible = true,
        })
      "#,
    )
    .expect("node mouse configuration");
    let area = Rect::new(0, 0, 2, 1);
    let mut buffer = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 2, 0), &mut buffer);

    let press = UiMouseEvent {
      kind: "press",
      button: Some("left"),
      direction: None,
      shift: false,
      alt: false,
      ctrl: false,
      row: 0,
      column: 0,
    };
    let first = config.lua.ui_hit_test(0, 0).expect("first node is hit");
    assert_eq!(
      config
        .lua
        .invoke_ui_mouse_callback(first.id, press)
        .expect("press callback"),
      vec![RuntimeCommand::Redraw, RuntimeCommand::SelectTab(2)]
    );
    let motion = UiMouseEvent {
      kind: "move",
      button: None,
      ..press
    };
    assert!(
      config
        .lua
        .invoke_ui_mouse_callback(first.id, motion)
        .expect("motion callback")
        .is_empty()
    );

    let second = config.lua.ui_hit_test(1, 0).expect("second node is hit");
    assert_ne!(second.id, first.id);
    assert!(
      config
        .lua
        .invoke_ui_mouse_callback(second.id, press)
        .expect("node without a callback")
        .is_empty()
    );
    assert_eq!(config.lua.ui_hit_test(5, 5), None);
  }

  #[test]
  fn bars_render_slice_ranges_alignment_and_inherited_style() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
      style::{
        Color,
        Modifier,
      },
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local centered = ui.align({
          content = ui.text({ text = "C" }),
          horizontal = "center",
          style = { fg = "green" },
        })
        cmd.event.on("TabSelected", function()
          centered.set("style", { fg = "yellow" })
        end)
        local content = ui.slices({
          slices = 3,
          items = {
            { index = 1, width = 1, content = ui.text({
              text = "L",
              style = { fg = "red", remove = { "bold" } },
            }) },
            { index = 2, width = 1, content = centered },
            { index = 3, width = 1, content = ui.align({
              content = ui.text({ text = "R" }),
              horizontal = "right",
            }) },
          },
        })
        saved_bar = cmd.ui.create({
          type = "bar",
          position = "top",
          content = content,
          style = { fg = "white", bg = "blue", bold = true },
          visible = true,
        })
      "#,
    )
    .expect("bar configuration");
    let options = config.lua.sync_options().expect("visible bar counts");
    assert_eq!((options.top_bars, options.bottom_bars), (1, 0));

    let area = Rect::new(0, 0, 12, 1);
    let mut buffer = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 12, 0), &mut buffer);

    assert_eq!(buffer[(0, 0)].symbol(), "L");
    assert_eq!(buffer[(5, 0)].symbol(), "C");
    assert_eq!(buffer[(11, 0)].symbol(), "R");
    assert_eq!(buffer[(2, 0)].style().bg, Some(Color::Blue));
    assert!(buffer[(2, 0)].style().add_modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(0, 0)].style().fg, Some(Color::Red));
    assert_eq!(buffer[(0, 0)].style().bg, Some(Color::Blue));
    assert!(!buffer[(0, 0)].style().add_modifier.contains(Modifier::BOLD));
    assert_eq!(buffer[(5, 0)].style().fg, Some(Color::Green));
    assert_eq!(buffer[(5, 0)].style().bg, Some(Color::Blue));
    assert!(buffer[(5, 0)].style().add_modifier.contains(Modifier::BOLD));

    let callbacks = config.lua.event_handlers("TabSelected");
    assert_eq!(
      config
        .lua
        .invoke_event_handler(&callbacks[0], &AppEvent::default())
        .expect("set Align style from a callback"),
      vec![RuntimeCommand::Redraw]
    );
    let mut updated = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 12, 0), &mut updated);
    assert_eq!(updated[(5, 0)].style().fg, Some(Color::Yellow));
    assert_eq!(updated[(5, 0)].style().bg, Some(Color::Blue));
  }

  #[test]
  fn fill_align_occupies_remaining_row_space_and_paints_its_background() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
      style::Color,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local aligned = ui.align({
          content = ui.text({ text = "R" }),
          horizontal = "right",
          fill = true,
          style = { bg = "blue" },
        })
        local content = ui.row({ ui.text({ text = "L" }), aligned })
        cmd.event.on("TabSelected", function()
          aligned.set("fill", false)
        end)
        cmd.ui.create({
          type = "bar",
          position = "top",
          content = content,
          style = { bg = "black" },
          visible = true,
        })
      "#,
    )
    .expect("fill Align configuration");

    let area = Rect::new(0, 0, 12, 1);
    let mut buffer = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 12, 0), &mut buffer);

    assert_eq!(buffer[(0, 0)].symbol(), "L");
    assert_eq!(buffer[(11, 0)].symbol(), "R");
    assert_eq!(buffer[(0, 0)].style().bg, Some(Color::Black));
    assert_eq!(buffer[(1, 0)].style().bg, Some(Color::Blue));
    assert_eq!(buffer[(6, 0)].style().bg, Some(Color::Blue));
    assert_eq!(buffer[(11, 0)].style().bg, Some(Color::Blue));

    let callbacks = config.lua.event_handlers("TabSelected");
    assert_eq!(
      config
        .lua
        .invoke_event_handler(&callbacks[0], &AppEvent::default())
        .expect("disable Align fill from a callback"),
      vec![RuntimeCommand::Redraw]
    );
    let mut compact = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 12, 0), &mut compact);
    assert_eq!(compact[(1, 0)].symbol(), "R");
    assert_eq!(compact[(1, 0)].style().bg, Some(Color::Blue));
    assert_eq!(compact[(2, 0)].style().bg, Some(Color::Black));
  }

  #[test]
  fn non_filling_align_style_stays_within_the_child_area() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
      style::Color,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local aligned = ui.align({
          content = ui.text({ text = "R" }),
          horizontal = "right",
          fill = false,
          style = { bg = "blue" },
        })
        local content = ui.row({
          ui.text({ text = "L" }),
          { content = aligned, size = "fill" },
        })
        cmd.ui.create({
          type = "bar",
          position = "top",
          content = content,
          style = { bg = "black" },
          visible = true,
        })
      "#,
    )
    .expect("non-filling Align configuration");

    let area = Rect::new(0, 0, 12, 1);
    let mut buffer = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 12, 0), &mut buffer);

    assert_eq!(buffer[(0, 0)].symbol(), "L");
    assert_eq!(buffer[(11, 0)].symbol(), "R");
    assert_eq!(buffer[(0, 0)].style().bg, Some(Color::Black));
    assert_eq!(buffer[(1, 0)].style().bg, Some(Color::Black));
    assert_eq!(buffer[(10, 0)].style().bg, Some(Color::Black));
    assert_eq!(buffer[(11, 0)].style().bg, Some(Color::Blue));
  }

  #[test]
  fn bar_height_errors_preserve_content_and_visibility_updates_reserved_rows() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        local label = ui.text({ text = "OK" })
        saved_bar = cmd.ui.create({
          type = "bar",
          position = "top",
          content = label,
          visible = true,
        })
        local text_ok = pcall(function() label.set("text", "one\ntwo") end)
        assert(not text_ok)
        local content_ok = pcall(function()
          saved_bar.set("content", ui.column({
            ui.text({ text = "one" }),
            ui.text({ text = "two" }),
          }))
        end)
        assert(not content_ok)
        cmd.event.on("TabSelected", function() saved_bar.hide() end)
      "#,
    )
    .expect("invalid mutations should be rejected without damaging the Bar");
    assert_eq!(config.lua.sync_options().expect("bar visibility").top_bars, 1);

    let area = Rect::new(0, 0, 8, 1);
    let mut buffer = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(area, Rect::new(0, 1, 8, 0), &mut buffer);
    assert_eq!(buffer[(0, 0)].symbol(), "O");

    let callback = config.lua.event_handlers("TabSelected").remove(0);
    let commands = config
      .lua
      .invoke_event_handler(&callback, &AppEvent::default())
      .expect("hide retained Bar");
    assert!(commands.contains(&RuntimeCommand::Redraw));
    assert_eq!(config.lua.sync_options().expect("hidden bar").top_bars, 0);
  }

  #[test]
  fn visible_bars_stack_in_creation_order_from_each_edge() {
    use ratatui::{
      buffer::Buffer,
      layout::Rect,
    };

    let config = load_config(
      r#"
        local ui = cmd.ui
        top_first = cmd.ui.create({ type = "bar", position = "top", content = ui.text({ text = "A" }), visible = true })
        bottom_first = cmd.ui.create({ type = "bar", position = "bottom", content = ui.text({ text = "C" }), visible = true })
        top_second = cmd.ui.create({ type = "bar", position = "top", content = ui.text({ text = "B" }), visible = true })
        bottom_second = cmd.ui.create({ type = "bar", position = "bottom", content = ui.text({ text = "D" }), visible = true })
      "#,
    )
    .expect("two top and bottom Bars");
    let options = config.lua.sync_options().expect("visible bars");
    assert_eq!((options.top_bars, options.bottom_bars), (2, 2));

    let area = Rect::new(0, 0, 8, 5);
    let mut buffer = Buffer::empty(area);
    config
      .lua
      .render_ui_bars(Rect::new(0, 0, 8, 2), Rect::new(0, 3, 8, 2), &mut buffer);
    assert_eq!(buffer[(0, 0)].symbol(), "A");
    assert_eq!(buffer[(0, 1)].symbol(), "B");
    assert_eq!(buffer[(0, 3)].symbol(), "D");
    assert_eq!(buffer[(0, 4)].symbol(), "C");
  }

  #[test]
  fn slice_layout_rejects_overlapping_and_out_of_range_items() {
    let overlapping = load_config(
      r#"
        local ui = cmd.ui
        ui.slices({
          slices = 4,
          items = {
            { index = 1, width = 3, content = ui.text({ text = "a" }) },
            { index = 3, width = 2, content = ui.text({ text = "b" }) },
          },
        })
      "#,
    );
    assert!(overlapping.is_err());

    let out_of_range = load_config(
      r#"
        local ui = cmd.ui
        ui.slices({
          slices = 4,
          items = {
            { index = 4, width = 2, content = ui.text({ text = "x" }) },
          },
        })
      "#,
    );
    assert!(out_of_range.is_err());
  }

  #[test]
  fn bars_reject_more_than_two_per_edge_and_multiline_content() {
    let too_many = load_config(
      r#"
        local ui = cmd.ui
        for _ = 1, 3 do
          cmd.ui.create({
            type = "bar",
            position = "top",
            content = ui.text({ text = "bar" }),
          })
        end
      "#,
    );
    assert!(too_many.is_err(), "a third bar at one edge must fail creation");

    let too_tall = load_config(
      r#"
        local ui = cmd.ui
        cmd.ui.create({
          type = "bar",
          position = "bottom",
          content = ui.column({
            ui.text({ text = "one" }),
            ui.text({ text = "two" }),
          }),
        })
      "#,
    );
    assert!(too_tall.is_err(), "bar content taller than one row must fail creation");
  }
}
