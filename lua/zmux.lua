---@meta

---@alias ZmuxColor string|integer

---@class ZmuxStyleGroupReference

---@class ZmuxStyle
---@field fg? ZmuxColor|ZmuxStyleGroupReference Foreground color or reference to another group's foreground.
---@field bg? ZmuxColor|ZmuxStyleGroupReference Background color or reference to another group's background.
---@field bold? boolean|ZmuxStyleGroupReference
---@field italic? boolean|ZmuxStyleGroupReference
---@field underline? boolean|ZmuxStyleGroupReference
---@field reverse? boolean|ZmuxStyleGroupReference
---@field remove? ZmuxStyleModifier[] Modifiers to remove from inherited inline styles.

---@alias ZmuxStyleModifier "bold"|"italic"|"underline"|"reverse"

---@class ZmuxTerminalState
---@field rows integer Current terminal row count.
---@field columns integer Current terminal column count.

---@class ZmuxTab
---@field id string Stable tab identifier for this application run, as a decimal string.
---@field name? string Custom Tab name, or nil when unnamed; the Bar then shows the process name, or only the index.
---@field index integer One-based tab index, unique within its Workspace; it stays with the Tab when other Tabs close.
---@field process? string Name of the tab's foreground process, or nil when unknown.
---@field directory? string Working directory of the tab's foreground process, or nil when unknown.
---@field selected boolean Whether this tab is currently selected.
---@field previous boolean Whether this tab is the one focused before the selected tab in its Workspace; false when that tab was removed.
---@field running boolean Whether the tab's shell process is still running.
---@field exit_code? integer Exit code when the process has exited.
---@field program_status? ZmuxProgramStatus Program status reported through OSC 7501, when the program reports one.

---@class ZmuxProgramStatus
---@field state "idle"|"working"|"done"|"blocked"|"error" Reported program state.
---@field app? string Stable program identifier (OSC 7501 `app`), when reported.
---@field kind? string What a blocked program waits for (`permission`, `question`, or `auth`), when reported.
---@field message? string Human-readable one-line message, when reported.

---@class ZmuxWorkspace
---@field id string Stable workspace identifier, as a decimal string.
---@field index integer One-based workspace position in the Session.
---@field name string Explicit name or working-directory basename.
---@field explicit_name? string Explicit Workspace name, nil when derived from the directory.
---@field working_directory string Starting directory for new tabs in this Workspace.
---@field selected boolean Whether this Workspace is active in the Session.
---@field previous boolean Whether this Workspace is the one focused before the active Workspace in its Session; false when that Workspace was removed.
---@field tabs table<integer, ZmuxTab> Tabs in this Workspace, keyed by stored index.
---@field active_tab ZmuxTab|nil Last active Tab in this Workspace.

---@class ZmuxSession
---@field id string Stable Session identifier as a decimal string; unlike the name, it does not change on rename.
---@field name string Session name.
---@field number string Legacy alias for `name`; unnamed Sessions derive it from the launch directory basename.
---@field active_workspace_id string Identifier of the active Workspace, as a decimal string.
---@field workspaces ZmuxWorkspace[] Workspaces in creation order.
---@field active_workspace ZmuxWorkspace|nil Currently active Workspace.

---@class ZmuxGlobalState
---@field session ZmuxSession|nil Current server-owned Session.
---@field workspaces ZmuxWorkspace[] Workspaces in the current Session.
---@field active_workspace ZmuxWorkspace|nil Currently active Workspace.
---@field tabs table<integer, ZmuxTab> Tabs in the active Workspace, keyed by stored index.
---@field active_tab ZmuxTab|nil Currently selected tab.
---@field last_error? string Most recent server command error, if any.
---@field leader_mode boolean Whether the prefix/leader key mode is active.
---@field machine? string Host name of the machine running zmux, or nil when unknown.
---@field terminal ZmuxTerminalState Current outer terminal dimensions.

---@alias ZmuxEventName
---| "PreAttach"
---| "ClientLoaded"
---| "ConfigLoaded"
---| "SessionCreated"
---| "SessionChanged"
---| "SessionClosed"
---| "LastErrorChanged"
---| "WorkspaceCreated"
---| "WorkspaceClosed"
---| "WorkspaceChanged"
---| "WorkspaceRenamed"
---| "WorkspaceDirectoryChanged"
---| "TabCreated"
---| "TabClosed"
---| "TabSelected"
---| "LeaderModeChanged"
---| "TerminalInfoChanged"
---| "TabRenamed"
---| "TabIndexChanged"
---| "SessionRenamed"
---| "ProcessExited"
---| "TerminalResized"
---| "TabProgramStatusChanged"

---@class ZmuxEvent
---@field name ZmuxEventName Event name.
---@field session_number? string Affected Session name, when applicable.
---@field session_id? string Affected Session identifier, when applicable.
---@field workspace_id? string Affected Workspace identifier, when applicable.
---@field workspace_index? integer Current one-based Workspace position, when applicable.
---@field previous_workspace_id? string Previously active Workspace identifier.
---@field workspace_name? string New Workspace name, for WorkspaceRenamed.
---@field workspace_directory? string New Workspace directory, for WorkspaceDirectoryChanged.
---@field tab_id? string Affected tab identifier, when applicable.
---@field index? integer Current one-based tab number, when applicable.
---@field previous_index? integer Previously selected one-based tab number.
---@field process? string Foreground process name, when applicable.
---@field tab_name? string New Tab name, for TabRenamed.
---@field directory? string Foreground process working directory, when applicable.
---@field exit_code? integer Process exit code, when available.
---@field program_status? ZmuxProgramStatus Program status for TabProgramStatusChanged, when available.
---@field rows? integer New terminal row count.
---@field columns? integer New terminal column count.
---@field active? boolean New leader-mode state, when applicable.

---@class ZmuxKeymapOptions
---@field desc? string Short description shown in the key-sequence popup.

---@class ZmuxEventScopeOptions
---@field session? string Only receive events for this Session identifier (g.session.id).
---@field workspace? string Only receive events for this Workspace identifier.
---@field tab? string Only receive events for this Tab identifier.

---@class ZmuxEventOptions: ZmuxEventScopeOptions
---@field await? boolean For PreAttach, wait for interactive work requested by this handler before attaching the Client.

---@class ZmuxEventApi
---@field on fun(name: ZmuxEventName|ZmuxEventName[], callback: fun(event: ZmuxEvent), opts?: ZmuxEventOptions): {unsubscribe: fun()} Register a callback for one or more application events. Returns a handle whose unsubscribe() removes the callback.

---@alias ZmuxPickerItem string|{label?: string, text?: string, value?: any}
---@alias ZmuxNotificationLevel "info"|"success"|"warn"|"err"
---@alias ZmuxNotificationContent string|ZmuxUiNodeHandle

---@class ZmuxNotificationCallOptions
---@field level? ZmuxNotificationLevel Notification style; defaults to "info".
---@field duration? integer Visible duration in milliseconds; overrides the configured level duration.

---@class ZmuxNotificationDurations
---@field info? integer Info notification duration in milliseconds; defaults to 3000.
---@field success? integer Success notification duration in milliseconds; defaults to the info duration.
---@field warn? integer Warning notification duration in milliseconds; defaults to the info duration.
---@field err? integer Error notification duration in milliseconds; defaults to the info duration.

---@class ZmuxNotificationOptions
---@field durations? ZmuxNotificationDurations Per-level notification durations in milliseconds.

---@class ZmuxKeyApi
---@field bind fun(keys: string, callback: fun()|nil, opts?: ZmuxKeymapOptions) Bind a neovim-notation key sequence after the configured prefix; pass nil to unbind.

---@alias ZmuxUiSize integer|"auto"|"fill"
---@alias ZmuxElementSize integer|"auto"
---@alias ZmuxDrawerSide "left"|"right"
---@alias ZmuxDrawerWidth ZmuxElementSize
---@alias ZmuxDrawerBorder "none"|"plain"|"rounded"|"double"|"thick"|"light_double_dashed"|"heavy_double_dashed"|"light_triple_dashed"|"heavy_triple_dashed"|"light_quadruple_dashed"|"heavy_quadruple_dashed"|"quadrant_inside"|"quadrant_outside"
---@alias ZmuxToastPosition "top_right"|"top_center"|"bottom_right"|"bottom_center"
---@alias ZmuxBarPosition "top"|"bottom"
---@alias ZmuxHorizontalAlignment "left"|"center"|"right"
---@alias ZmuxUiElementProperty "side"|"width"|"height"|"x"|"y"|"position"|"duration"|"title"|"border"|"border_style"|"style"|"visible"|"content"|"keys"|"on_key"|"on_paste"|"on_mouse"|"on_focus"|"on_blur"|"on_show"|"on_hide"
---@alias ZmuxStyleSource ZmuxStyle|ZmuxStyleGroupReference
---@alias ZmuxUiElementLifecycleCallback fun(element: ZmuxUiElementHandle) Called after the Element's state changes.
---@alias ZmuxUiMouseCallback fun(target: ZmuxUiElementHandle|ZmuxUiNodeHandle, event: ZmuxUiMouseEvent) Called with the Element or node handle that received the pointer event.
---@alias ZmuxUiElementPropertyValue ZmuxDrawerSide|ZmuxElementSize|integer|string|boolean|ZmuxDrawerBorder|ZmuxStyleSource|ZmuxUiNodeHandle|ZmuxUiKeyBinding[]|fun(element: ZmuxUiElementHandle, key: ZmuxUiKey)|fun(element: ZmuxUiElementHandle, text: string)|ZmuxUiMouseCallback|ZmuxUiElementLifecycleCallback
---@alias ZmuxDrawerProperty ZmuxUiElementProperty
---@alias ZmuxDrawerPropertyValue ZmuxUiElementPropertyValue
---@alias ZmuxTextProperty "text"|"style"
---@alias ZmuxLayoutProperty "children"
---@alias ZmuxSlicesProperty "slices"|"items"
---@alias ZmuxAlignProperty "content"|"horizontal"|"style"|"fill"

---@class ZmuxUiKeyBinding
---@field key string Neovim-notation single key for this binding.
---@field action fun(element: ZmuxUiElementHandle, key: ZmuxUiKey) Callback invoked when the key is pressed.
---@field desc? string Optional description; Modal elements display described bindings in a bottom legend.

---@class ZmuxUiMouseEvent
---@field kind "press"|"release"|"drag"|"move"|"scroll" Pointer activity. Drag events reach UI targets even when the application does not request drag reporting.
---@field button? "left"|"middle"|"right" Mouse button for press, release, and drag events.
---@field direction? "up"|"down"|"left"|"right" Wheel direction for scroll events.
---@field modifiers ZmuxUiMouseModifiers Modifier keys held during the event.
---@field row integer Zero-based row relative to the receiving node or Element area.
---@field column integer Zero-based column relative to the receiving node or Element area.

---@class ZmuxUiMouseModifiers
---@field shift boolean Whether Shift was held.
---@field alt boolean Whether Alt was held.
---@field ctrl boolean Whether Control was held.

---@class ZmuxUiKey
---@field key string Neovim-notation key that triggered the binding, including modifiers.
---@field text? string Printable character produced by the key, with Shift applied; nil for modified command keys.
---@field ctrl boolean Whether Control was pressed.
---@field alt boolean Whether Alt was pressed.
---@field shift boolean Whether Shift was pressed.
---@field is_repeat boolean Whether this is a repeated key event.

---@class ZmuxUiNodeHandle Lua keeps detached nodes alive while this handle is reachable; a parent Layout or Element owns attached nodes.
---@field set fun(property: ZmuxTextProperty|ZmuxLayoutProperty|ZmuxSlicesProperty|ZmuxAlignProperty|"on_mouse", value: string|ZmuxStyleSource|ZmuxLayoutChild[]|ZmuxSlicesItems|integer|ZmuxUiNodeHandle|ZmuxHorizontalAlignment|ZmuxUiMouseCallback|nil) Set a typed property or clear a mouse callback; mutations automatically schedule a redraw.
---@field destroy fun() Remove this node from its parent Layout or Slices and free it. Refused for an Align's content and an Element's content; the handle is invalid afterwards.

---@alias ZmuxUiNodeEventCallback fun(node: ZmuxUiNodeHandle, event: ZmuxEvent)

---@class ZmuxUiNodeEventSubscription
---@field [1] ZmuxEventName|ZmuxEventName[] Event name, or an array of names that share the callback.
---@field [2] ZmuxUiNodeEventCallback Callback invoked with this node and the application event.
---@field [3]? ZmuxEventScopeOptions Optional scope; the event must carry the scoped object.

---@alias ZmuxUiNodeEvents ZmuxUiNodeEventSubscription[] Subscription tuples `{ names, callback, options? }`, registered when the node is created and removed when it is destroyed.

---@class ZmuxUiNodeEventOptions
---@field events? ZmuxUiNodeEvents Event handlers for application events.

---@class ZmuxTextOptions
---@field text string Initial text; newlines create additional unwrapped lines.
---@field style? ZmuxStyleSource Initial text style or named style group.
---@field events? ZmuxUiNodeEvents Event handlers called as callback(text_handle, event).

---@class ZmuxTextHandle: ZmuxUiNodeHandle
---@field set fun(property: ZmuxTextProperty|"on_mouse", value: string|ZmuxStyleSource|ZmuxUiMouseCallback|nil) Set text, its style, or its mouse callback.

---@alias ZmuxLayoutChild ZmuxUiNodeHandle|{content: ZmuxUiNodeHandle, size?: ZmuxUiSize}

---@class ZmuxLayoutHandle: ZmuxUiNodeHandle
---@field set fun(property: ZmuxLayoutProperty|"on_mouse", value: ZmuxLayoutChild[]|ZmuxUiMouseCallback|nil) Replace this Layout's children or set its mouse callback.

---@class ZmuxSlicesItem
---@field index integer One-based first slice occupied by this item.
---@field width integer Slice width, measured in the number of slices occupied.
---@field content ZmuxUiNodeHandle Content rendered within the assigned slice range.

---@alias ZmuxSlicesItems ZmuxSlicesItem[]

---@class ZmuxSlicesOptions
---@field slices integer Positive number of equal-width horizontal slices.
---@field items ZmuxSlicesItems Slice ranges may be empty but cannot overlap or exceed the slice count.
---@field events? ZmuxUiNodeEvents Event handlers called as callback(slices_handle, event).

---@class ZmuxSlicesHandle: ZmuxUiNodeHandle
---@field set fun(property: ZmuxSlicesProperty|"on_mouse", value: ZmuxSlicesItems|integer|ZmuxUiMouseCallback|nil) Replace the slice count or its items, or set its mouse callback.

---@class ZmuxAlignOptions
---@field content ZmuxUiNodeHandle Child tree positioned within the full allocated area.
---@field horizontal? ZmuxHorizontalAlignment Horizontal position; defaults to "left".
---@field style? ZmuxStyleSource Style painted across the allocated area when fill is true, otherwise only across the child area; inherited by the child tree.
---@field fill? boolean Whether a parent row should allocate its remaining width to this Align; defaults to false.
---@field events? ZmuxUiNodeEvents Event handlers called as callback(align_handle, event).

---@class ZmuxAlignHandle: ZmuxUiNodeHandle
---@field set fun(property: ZmuxAlignProperty|"on_mouse", value: ZmuxUiNodeHandle|ZmuxHorizontalAlignment|ZmuxStyleSource|boolean|ZmuxUiMouseCallback|nil) Set the child tree, alignment, style, fill behavior, or mouse callback.

---@class ZmuxBarOptions
---@field type "bar"
---@field position? ZmuxBarPosition Top or bottom edge. Defaults to "top".
---@field content ZmuxUiNodeHandle One-row UI tree; taller content is an error.
---@field style? ZmuxStyleSource Base style group or style table applied across the full row and inherited by descendants.
---@field visible? boolean Initial visibility. Defaults to false.
---@field on_show? ZmuxUiElementLifecycleCallback Called when this Bar becomes visible.
---@field on_hide? ZmuxUiElementLifecycleCallback Called when this Bar becomes hidden.
---@field on_mouse? ZmuxUiMouseCallback Receives mouse events on this Bar's cells that no content node covers.

---@class ZmuxDrawerOptions
---@field type? "drawer" Element type; defaults to "drawer".
---@field side? ZmuxDrawerSide Edge to attach to. Defaults to "left".
---@field width? ZmuxDrawerWidth Fixed cell width or content-sized "auto". Defaults to "auto".
---@field title? string Optional border title.
---@field border? ZmuxDrawerBorder Ratatui border preset. Defaults to "plain".
---@field border_style? ZmuxStyleSource Border style group or style table.
---@field content ZmuxUiNodeHandle Nested content tree.
---@field keys? ZmuxUiKeyBinding[] Direct single-key bindings active while this element is focused.
---@field on_key? fun(element: ZmuxUiElementHandle, key: ZmuxUiKey) Fallback for focused key events without a direct binding.
---@field on_paste? fun(element: ZmuxUiElementHandle, text: string) Handle a whole pasted text payload while focused.
---@field on_focus? ZmuxUiElementLifecycleCallback Called when this Drawer receives keyboard focus.
---@field on_blur? ZmuxUiElementLifecycleCallback Called when this Drawer loses keyboard focus.
---@field on_show? ZmuxUiElementLifecycleCallback Called when this Drawer becomes visible.
---@field on_hide? ZmuxUiElementLifecycleCallback Called when this Drawer becomes hidden.
---@field on_mouse? ZmuxUiMouseCallback Receives mouse events on this Drawer's border and on cells its content nodes do not cover.
---@field visible? boolean Initial visibility. Defaults to false.

---@class ZmuxModalOptions
---@field type "modal"
---@field width? ZmuxElementSize Width in cells or "auto"; defaults to content width.
---@field height? ZmuxElementSize Height in cells or "auto"; defaults to content height.
---@field title? string Optional border title.
---@field border? ZmuxDrawerBorder Ratatui border preset. Defaults to "plain".
---@field border_style? ZmuxStyleSource Border style group or style table.
---@field content ZmuxUiNodeHandle Nested content tree.
---@field keys? ZmuxUiKeyBinding[] Direct bindings; described keys appear in a bottom legend. Modal input is captured, and unhandled Escape dismisses it by default.
---@field on_key? fun(element: ZmuxUiElementHandle, key: ZmuxUiKey) Fallback for focused key events without a direct binding.
---@field on_paste? fun(element: ZmuxUiElementHandle, text: string) Handle a whole pasted text payload while focused.
---@field on_focus? ZmuxUiElementLifecycleCallback Called when this Modal receives keyboard focus.
---@field on_blur? ZmuxUiElementLifecycleCallback Called when this Modal loses keyboard focus.
---@field on_show? ZmuxUiElementLifecycleCallback Called when this Modal becomes visible.
---@field on_hide? ZmuxUiElementLifecycleCallback Called when this Modal becomes hidden.
---@field on_mouse? ZmuxUiMouseCallback Receives mouse events on this Modal's border and on cells its content nodes do not cover.
---@field visible? boolean Initial visibility. Defaults to false.

---@class ZmuxPopoverOptions
---@field type "popover"
---@field x? integer Horizontal cell offset in the UI area; defaults to 0 and is clamped to fit.
---@field y? integer Vertical cell offset in the UI area; defaults to 0 and is clamped to fit.
---@field width? ZmuxElementSize Width in cells or "auto"; defaults to content width.
---@field height? ZmuxElementSize Height in cells or "auto"; defaults to content height.
---@field title? string Optional border title.
---@field border? ZmuxDrawerBorder Ratatui border preset. Defaults to "plain".
---@field border_style? ZmuxStyleSource Border style group or style table.
---@field content ZmuxUiNodeHandle Nested content tree.
---@field keys? ZmuxUiKeyBinding[] Direct single-key bindings; popover input is captured, and unhandled Escape dismisses it by default.
---@field on_key? fun(element: ZmuxUiElementHandle, key: ZmuxUiKey) Fallback for focused key events without a direct binding.
---@field on_paste? fun(element: ZmuxUiElementHandle, text: string) Handle a whole pasted text payload while focused.
---@field on_focus? ZmuxUiElementLifecycleCallback Called when this Popover receives keyboard focus.
---@field on_blur? ZmuxUiElementLifecycleCallback Called when this Popover loses keyboard focus.
---@field on_show? ZmuxUiElementLifecycleCallback Called when this Popover becomes visible.
---@field on_hide? ZmuxUiElementLifecycleCallback Called when this Popover becomes hidden.
---@field on_mouse? ZmuxUiMouseCallback Receives mouse events on this Popover's border and on cells its content nodes do not cover.
---@field visible? boolean Initial visibility. Defaults to false.

---@class ZmuxBottomPanelOptions
---@field type "bottom_panel"
---@field height? ZmuxElementSize Height in cells or "auto"; defaults to content height.
---@field title? string Optional border title.
---@field border? ZmuxDrawerBorder Ratatui border preset. Defaults to "plain".
---@field border_style? ZmuxStyleSource Border style group or style table.
---@field content ZmuxUiNodeHandle Nested content tree.
---@field keys? ZmuxUiKeyBinding[] Direct single-key bindings while focused.
---@field on_key? fun(element: ZmuxUiElementHandle, key: ZmuxUiKey) Fallback for focused key events without a direct binding.
---@field on_paste? fun(element: ZmuxUiElementHandle, text: string) Handle a whole pasted text payload while focused.
---@field on_focus? ZmuxUiElementLifecycleCallback Called when this Bottom Panel receives keyboard focus.
---@field on_blur? ZmuxUiElementLifecycleCallback Called when this Bottom Panel loses keyboard focus.
---@field on_show? ZmuxUiElementLifecycleCallback Called when this Bottom Panel becomes visible.
---@field on_hide? ZmuxUiElementLifecycleCallback Called when this Bottom Panel becomes hidden.
---@field on_mouse? ZmuxUiMouseCallback Receives mouse events on this Bottom Panel's border and on cells its content nodes do not cover.
---@field visible? boolean Initial visibility. Defaults to false.

---@class ZmuxToastOptions
---@field type "toast"
---@field position? ZmuxToastPosition Screen corner or center edge; defaults to "top_right".
---@field duration? integer Visible duration in milliseconds; defaults to 3000.
---@field title? string Optional border title.
---@field border? ZmuxDrawerBorder Ratatui border preset. Defaults to "quadrant_outside".
---@field border_style? ZmuxStyleSource Border style group or style table; defaults to the `Toast.Border` theme group.
---@field style? ZmuxStyleSource Base style applied to the window background and inherited by descendants; defaults to `Toast.Background`.
---@field content ZmuxUiNodeHandle Nested content tree.
---@field visible? boolean Initial visibility. Defaults to false.
---@field on_show? ZmuxUiElementLifecycleCallback Called when this Toast becomes visible.
---@field on_hide? ZmuxUiElementLifecycleCallback Called when this Toast becomes hidden or expires.
---@field on_mouse? ZmuxUiMouseCallback Receives mouse events on this Toast's border and on cells its content nodes do not cover.

---@alias ZmuxUiElementOptions ZmuxBarOptions|ZmuxDrawerOptions|ZmuxModalOptions|ZmuxPopoverOptions|ZmuxBottomPanelOptions|ZmuxToastOptions

---@class ZmuxUiElementHandle This UI Element is disposed after its handle becomes unreachable and Lua collects it; a visible Toast remains until it expires, and hiding an element does not release it.
---@field set fun(property: ZmuxUiElementProperty, value: ZmuxUiElementPropertyValue|nil) Set a typed property or clear a callback; visual changes automatically schedule a redraw.
---@field show fun() Show this element; Modal and Popover are focused automatically.
---@field hide fun() Hide this element and release its focus if needed.
---@field toggle fun() Toggle visibility; showing Modal and Popover focuses them.
---@field focus fun() Focus this element, showing it if necessary. Bars and Toasts cannot be focused.
---@field blur fun() Return keyboard focus to the terminal; Modal and Popover elements must be hidden instead.

---@alias ZmuxDrawerHandle ZmuxUiElementHandle

---@alias ZmuxColorDefinitions table<string, ZmuxColor> Named colors and roles; a string name references another color, and #rrggbb or an integer is a literal.

---@class ZmuxStyleApi
---@field ref fun(name: string): ZmuxStyleGroupReference Create a reference to a group or to the same property in that group.
---@field create fun(name: string, definition: ZmuxStyle) Create or update an active group; existing UI references update immediately.
---@field define_theme fun(name: string, colors: ZmuxColorDefinitions, groups: table<string, ZmuxStyle>) Create a theme or field-level merge into an existing one; defining the active theme applies it immediately.
---@field apply_theme fun(name: string) Atomically apply a registered theme; groups it omits remain unchanged.
---@field themes fun(): string[] Return registered theme names in sorted order.

---@class ZmuxPickItemOptions
---@field title? string Picker title; defaults to "Choose".
---@field query? string Initial fuzzy query; defaults to an empty query.

---@class ZmuxPickPathOptions
---@field show_hidden? boolean Start with hidden entries visible; defaults to false and resets for every picker invocation.
---@field query? string Initial fuzzy query for the current directory; defaults to an empty query.

---@class ZmuxUiPickApi
---@field item fun(items: ZmuxPickerItem[], callback: fun(item: any|nil), options?: ZmuxPickItemOptions) Open a generic fuzzy picker and call back with the chosen item or nil on Escape.
---@field file fun(start_path: string, callback: fun(path: string|nil), options?: ZmuxPickPathOptions) Open a file picker from an absolute directory and call back with the selected path or nil on Escape; `<C-h>` toggles hidden entries.
---@field dir fun(start_path: string, callback: fun(path: string|nil), options?: ZmuxPickPathOptions) Open a directory picker from an absolute directory and call back with the selected path or nil on Escape; `<C-h>` toggles hidden entries.

---@class ZmuxUiApi Constructors are available during config loading and mutation-safe callbacks.
---@field pick ZmuxUiPickApi Built-in item, file, and directory picker functions; each can be replaced independently.
---@field notify fun(content: ZmuxNotificationContent, options?: ZmuxNotificationCallOptions) Show a styled notification; string messages are retained in the default 100-message text history, while UI nodes are shown but not saved.
---@field show_notifications fun() Open the default Lua notification history dialog; replace this function to customize the viewer.
---@field redraw fun() Request a client redraw.
---@field create fun(options: ZmuxUiElementOptions): ZmuxUiElementHandle Create a Bar, Drawer, Modal, Popover, Bottom Panel, or Toast.
---@field input fun(options?: ZmuxInputOptions, callback: fun(value: string|nil)) Open a single-line text modal; Enter calls back with the text (possibly empty), Escape with nil.
---@field text fun(options: ZmuxTextOptions): ZmuxTextHandle Create a Text node.
---@field row fun(children: ZmuxLayoutChild[], options?: ZmuxUiNodeEventOptions): ZmuxLayoutHandle Create a horizontal Layout.
---@field column fun(children: ZmuxLayoutChild[], options?: ZmuxUiNodeEventOptions): ZmuxLayoutHandle Create a vertical Layout.
---@field slices fun(options: ZmuxSlicesOptions): ZmuxSlicesHandle Partition an area into proportional horizontal slices and assign item ranges.
---@field align fun(options: ZmuxAlignOptions): ZmuxAlignHandle Position a child tree within the full area allocated by its parent.

---@class ZmuxConfigApi
---@field reload fun() Reload the active Client's config file, even when automatic live reload is disabled.

---@class ZmuxClientApi
---@field detach fun() Detach the Client while preserving its Session.

---@class ZmuxServerApi
---@field stop fun() Stop the Server and all Sessions.

---@class ZmuxSessionCreateOptions
---@field name? string Session name; omitted names derive it from the working directory basename.
---@field working_directory? string Initial Workspace directory; defaults to the active Workspace directory.
---@field workspace_name? string Optional explicit name for the initial Workspace.
---@field callback? fun(id: string) Called with the new Session id after success.

---@class ZmuxFileSystemEntry
---@field name string Entry name.
---@field path string Absolute path to the entry.
---@field is_dir boolean Whether the entry is a directory.
---@field is_file boolean Whether the entry is a file.

---@class ZmuxReadDirOptions
---@field dirs_only? boolean Return only directories; defaults to false.
---@field show_hidden? boolean Include hidden files and directories; defaults to false.

---@class ZmuxFileSystemApi
---@field read_dir fun(path: string, options?: ZmuxReadDirOptions): ZmuxFileSystemEntry[] List immediate entries in an absolute directory, sorted by name.
---@field parent fun(path: string): string|nil Return the parent of an absolute path, or nil when it has no parent.

---@class ZmuxInputOptions
---@field title? string Modal title; defaults to "Input".
---@field prompt? string Label shown before the entered text.
---@field value? string Initial text.
---@field placeholder? string Hint shown while the text is empty.
---@field keys? ZmuxUiKeyBinding[] Additional focused bindings; later duplicates override earlier ones.

---@class ZmuxSessionFocusOptions
---@field id? string Stable Session id; give exactly one of `id` or `name`.
---@field name? string Session name; give exactly one of `id` or `name`.

---@class ZmuxIdFocusOptions
---@field id string Stable identifier of the target.

---@class ZmuxTabCreateOptions
---@field workspace? string Parent Workspace id; defaults to the active Workspace in TUI runtime.
---@field name? string Optional custom Tab name; omitted names leave the Tab unnamed.
---@field command? string[] Command to run in the Tab instead of a shell (first item is the program). Command Tabs are retained after exit for inspection.
---@field callback? fun(id: string) Called with the new Tab id after success.

---@class ZmuxTabFocusOptions
---@field id? string Stable Tab id; give exactly one of `id` or `index`.
---@field index? integer One-based stored index in the active Workspace; give exactly one of `id` or `index`.

---@class ZmuxSessionSummary
---@field id string Stable Session identifier, as a decimal string.
---@field name string Session name.
---@field workspace_count integer Number of Workspaces in the Session.
---@field tab_count integer Number of Tabs across the Session.

---@class ZmuxWorkspaceSummary
---@field id string Stable Workspace identifier.
---@field name string Explicit or derived Workspace name.
---@field working_directory string Directory used for new Tabs.
---@field selected boolean Whether this Workspace is active in its Session.

---@class ZmuxTabSummary
---@field id string Stable Tab identifier.
---@field name? string Custom Tab name, omitted when unnamed.
---@field process? string Foreground process name, when known.
---@field directory? string Foreground process directory, when known.
---@field exit_code? integer Process exit code, omitted while running.
---@field program_status? ZmuxProgramStatus Program status reported through OSC 7501, when reported.
---@field selected boolean Whether this Tab is active in its Workspace.

---@class ZmuxListOptions
---@field session? string Session id whose Workspaces to list.
---@field workspace? string Workspace id whose Tabs to list.

---@class ZmuxSessionUpdateOptions
---@field id? string Session id; defaults to the active Session in TUI runtime.
---@field name string New Session name.

---@class ZmuxIdOptions
---@field id? string Target id; defaults to the active entity in TUI runtime.

---@class ZmuxSessionPickOptions
---@field query? string Initial fuzzy query; defaults to an empty query.

---@class ZmuxSessionUiApi
---@field create fun() Open the default Session creation dialog; replace this function to customize it.
---@field edit fun() Open the default active Session editor; replace this function to customize it.
---@field pick fun(callback?: fun(id: string|nil), options?: ZmuxSessionPickOptions) Open the default Session picker; without a callback it focuses the chosen Session.

---@class ZmuxSessionApi
---@field ui ZmuxSessionUiApi Lua defaults for Session dialogs and pickers.
---@field create fun(options?: ZmuxSessionCreateOptions) Create a Session and switch this Client to it.
---@field list fun(): ZmuxSessionSummary[] Return the Sessions currently on the Server.
---@field update fun(options: ZmuxSessionUpdateOptions) Rename a Session.
---@field remove fun(options?: ZmuxIdOptions) Remove a Session; defaults to the active Session in TUI runtime.
---@field focus fun(target: ZmuxSessionFocusOptions) Switch this Client to an existing Session by exactly one of `id` or `name`.
---@field last fun() Switch this Client back to the Session it was focused on before the current one.

---@class ZmuxWorkspaceCreateOptions
---@field session? string Parent Session id; defaults to the active Session in TUI runtime.
---@field working_directory string Directory for the new Workspace.
---@field name? string Optional explicit Workspace name; omitted names use the server's default.
---@field callback? fun(id: string) Called with the new Workspace id after success.

---@class ZmuxWorkspaceUpdateOptions
---@field id? string Workspace id; defaults to the active Workspace in TUI runtime.
---@field working_directory string New directory for the Workspace.
---@field name? string New explicit name; omission preserves it, while an empty string clears it.

---@class ZmuxWorkspaceUiApi
---@field create fun() Open the default Workspace creation dialog; replace this function to customize it.
---@field edit fun() Open the default active Workspace editor; replace this function to customize it.
---@field pick fun() Open the default Workspace picker.

---@class ZmuxWorkspaceApi
---@field ui ZmuxWorkspaceUiApi Lua defaults for Workspace dialogs and pickers.
---@field create fun(options: ZmuxWorkspaceCreateOptions) Create a Workspace and its initial Tab.
---@field list fun(options?: ZmuxListOptions): ZmuxWorkspaceSummary[] Return Workspaces in the selected Session.
---@field update fun(options: ZmuxWorkspaceUpdateOptions) Update a Workspace's directory and name.
---@field remove fun(options?: ZmuxIdOptions) Remove a Workspace; defaults to the active Workspace in TUI runtime.
---@field next fun() Focus the next Workspace.
---@field previous fun() Focus the previous Workspace.
---@field focus fun(target: ZmuxIdFocusOptions) Focus a Workspace by its stable `id`.
---@field last fun() Focus the Workspace focused before the current one in this Session.

---@class ZmuxTabUpdateOptions
---@field id? string Tab id; defaults to the active Tab in TUI runtime.
---@field name? string New custom name; an empty string clears it.
---@field index? integer One-based index; an index held by another Tab swaps the two.

---@class ZmuxTabSendOptions
---@field id? string Tab id; defaults to the active Tab in TUI runtime and is required headlessly.
---@field text string Raw text written to the Tab's PTY; each `\n` is sent as Enter.
---@field submit? boolean Paste the text and press Enter as one queued unit (one trailing newline is dropped first).

---@class ZmuxTabSendKeyOptions
---@field id? string Tab id; defaults to the active Tab in TUI runtime and is required headlessly.
---@field keys string[] Named key presses (e.g. `enter`, `ctrl+c`, `shift+left`). Printable keys use a US layout.

---@class ZmuxTabCaptureOptions
---@field id string Tab id (required headlessly).
---@field trim? boolean Remove trailing blank lines.
---@field unwrap? boolean Join lines the terminal soft-wrapped.

---@class ZmuxTerminalCapture
---@field text string Screen and scrollback text, one line per row.
---@field rows integer Terminal row count when captured.
---@field columns integer Terminal column count when captured.
---@field exit_code? integer Process exit code, omitted while running.

---@class ZmuxTabWaitOptions
---@field id string Tab id (required headlessly).
---@field workspace string Workspace id (required headlessly; the Tab is found by polling the Workspace's Tabs).
---@field timeout_ms? integer Give up after this many milliseconds; omit to wait forever. Raises on timeout.

---@class ZmuxTabUiApi
---@field edit fun() Open the default active Tab editor; replace this function to customize it.

---@class ZmuxTabApi
---@field ui ZmuxTabUiApi Lua defaults for Tab dialogs.
---@field create fun(options?: ZmuxTabCreateOptions) Request creation of a terminal Tab.
---@field list fun(options?: ZmuxListOptions): ZmuxTabSummary[] Return Tabs in the selected Workspace.
---@field update fun(options: ZmuxTabUpdateOptions) Rename and/or move a Tab.
---@field remove fun(options?: ZmuxIdOptions) Remove a Tab; defaults to the active Tab in TUI runtime.
---@field send fun(options: ZmuxTabSendOptions) Queue raw text for a Tab's PTY without blocking; returns after queueing, not after the program reads it.
---@field send_key fun(options: ZmuxTabSendKeyOptions) Queue named key presses for a Tab's PTY without blocking.
---@field capture fun(options: ZmuxTabCaptureOptions): ZmuxTerminalCapture Return a Tab's terminal text. Headless only.
---@field wait fun(options: ZmuxTabWaitOptions): { exit_code: integer } Block until a Tab's process exits and return its exit code. Headless only.
---@field next fun() Request focus of the next Tab.
---@field previous fun() Request focus of the previous Tab.
---@field last fun() Request focus of the Tab focused before the current one in this Workspace.
---@field focus fun(target: ZmuxTabFocusOptions) Request focus of a Tab by exactly one of `id` or one-based stored `index`; an index is resolved in the active Workspace.

---@class ZmuxPreAttachSessionApi
---@field list fun(): ZmuxSessionSummary[] Return the Sessions currently on the Server.
---@field update fun(options: ZmuxSessionUpdateOptions) Rename the selected Session, or the Session named by `id`.
---@field remove fun(options?: ZmuxIdOptions) Remove the selected Session, or the Session named by `id`.

---@class ZmuxPreAttachWorkspaceApi
---@field list fun(options?: ZmuxListOptions): ZmuxWorkspaceSummary[] Return Workspaces in the selected Session.
---@field create fun(options: ZmuxWorkspaceCreateOptions) Create a Workspace in the selected Session before Client attachment.
---@field update fun(options: ZmuxWorkspaceUpdateOptions) Rename and/or change the directory of a Workspace; `id` is required.
---@field remove fun(options: ZmuxIdOptions) Remove a Workspace; `id` is required.

---@class ZmuxPreAttachTabApi
---@field list fun(options?: ZmuxListOptions): ZmuxTabSummary[] Return Tabs in the selected Workspace.
---@field create fun(options: ZmuxTabCreateOptions) Create a Tab; `workspace` is required.
---@field update fun(options: ZmuxTabUpdateOptions) Rename and/or move a Tab; `id` is required.
---@field remove fun(options: ZmuxIdOptions) Remove a Tab; `id` is required.

---@class ZmuxPreAttachApi
---@field session ZmuxPreAttachSessionApi
---@field workspace ZmuxPreAttachWorkspaceApi
---@field tab ZmuxPreAttachTabApi

---@class ZmuxUtilApi
---@field merge fun(...) Merges any number of arrays, dictionaries, or nested tables

---@class ZmuxLaunchState
---@field command string Original CLI subcommand (informational; changing it does not change dispatch).
---@field session? string Session selected for the Client; resolve this before the PreAttach hook.
---@field create_if_missing boolean Whether a missing named Session should be created.
---@field fail_if_exists boolean Whether startup should fail when the named Session already exists.
---@field require_session boolean Whether startup requires an existing selected Session.
---@field picker_query? string Initial fuzzy query from `list --attach`; visible to PreAttach hooks.
---@field working_directory string Working directory used when creating a Session.

---@class ZmuxCommandApi
---@field util ZmuxUtilApi
---@field key ZmuxKeyApi
---@field event ZmuxEventApi
---@field ui ZmuxUiApi
---@field style ZmuxStyleApi
---@field config ZmuxConfigApi
---@field client ZmuxClientApi
---@field server ZmuxServerApi
---@field session ZmuxSessionApi
---@field workspace ZmuxWorkspaceApi
---@field tab ZmuxTabApi
---@field fs ZmuxFileSystemApi
---@field pre_attach ZmuxPreAttachApi Server-owned changes applied during `PreAttach` before Client attachment.

---@class ZmuxWhichOptions
---@field maxcolumns? integer Maximum number of which-key columns. Defaults to 7.
---@field maxheight? integer|string Maximum dialog height in rows or as a percentage string, clamped to 60% of the screen. Defaults to "55%".

---@class ZmuxPtyOptions
---@field border? ZmuxDrawerBorder Border preset around the PTY; defaults to "plain". Use "none" to disable it.
---@field border_style? ZmuxStyleSource Border style group or style table.

---@class ZmuxUIOptions
---@field which? ZmuxWhichOptions
---@field pty? ZmuxPtyOptions

---@class ZmuxOptions
---@field config_version integer Required config API version; must be 1, matching `zmux.config_api_version`.
---@field notify? ZmuxNotificationOptions Notification defaults, including per-level dismissal durations.
---@field cursor_shape? "block"|"underline"|"bar"
---@field set_clipboard? "on"|"external"|"off" Where clipboard writes go: "on" writes both the local system clipboard and OSC 52 to the outer terminal, "external" only OSC 52, "off" only the local system clipboard. Defaults to "on".
---@field get_clipboard? "both"|"request"|"buffer"|"off" How application clipboard-read requests are answered: "both" queries the outer terminal first and falls back to the last copied text, "request" only queries, "buffer" only uses the last copied text, "off" ignores them. Defaults to "both".
---@field live_reload? boolean Watch the active Client's config file for changes; defaults to false.
---@field default_shell? string Shell executable for newly created sessions. Defaults to $SHELL on Unix; on Windows zmux prefers pwsh, then powershell, then cmd.exe.
---@field prefix_key? string Prefix key in neovim notation. Defaults to <C-Space>.
---@field sequence_timeout_ms? integer Timeout in milliseconds between sequence keys. Defaults to 700; zero disables timeout.
---@field ui? ZmuxUIOptions

---@type ZmuxCommandApi
cmd = {}

---@type ZmuxOptions
opt = {}

---@type ZmuxGlobalState
g = {}

---@type ZmuxGlobalState
global = g

---@type string[] Raw command-line arguments passed to zmux, excluding the executable name.
args = {}

---@type fun(module: string): any Load a Lua module; prefix with "./" to resolve relative to the importing file.
import = function(module) end

---@type ZmuxLaunchState
launch = {}

---@class ZmuxInfoApi
---@type ZmuxInfoApi
inf = {}

---@class ZmuxRuntimeApi
---@field version string Version of the running zmux program.
---@field config_api_version integer Config API version supported by this program.
---@type ZmuxRuntimeApi
zmux = {}
