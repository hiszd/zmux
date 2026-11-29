# UI Elements

UI Elements are client-local interface regions created from Lua. They can be built while loading config or inside runtime event, key, picker-completion, and focused-UI key callbacks. Rust and Lua-managed UI resolve style groups through the same per-Client registry.

For typed signatures, see [`lua/zmux.lua`](../../lua/zmux.lua).

## Style groups

Each Client starts with the built-in `default` theme. The groups defined by that theme are:

- PTY: `Pty.Border`.
- Bars: `Bar`, `Bar.Tab`, `Bar.TabActive`, `Bar.Leader`, `Bar.LeaderActive`, `Bar.Status`, and `Bar.Error`.
- Modals: `Modal.Border`, `Modal.Background`, `Modal.Query`, `Modal.Selected`, `Modal.Input`, `Modal.Item`, and `Modal.Footer`.
- Toasts and notifications: `Toast.Border`, `Toast.Background`, `Notify.Border`, `Notify.Background`, `Notify.Info`, `Notify.Success`, `Notify.Warn`, and `Notify.Err`.
- Which-key: `WhichKey.Border`, `WhichKey.Background`, `WhichKey.Header`, `WhichKey.Prefix`, `WhichKey.Footer`, `WhichKey.Key`, and `WhichKey.Description`.
- Warnings: `Warning.Key` and `Warning.Reload`.

`Bar.LeaderIndicator` is a custom group used by the installed sample config and styled by its `ocean` theme patch; it is not part of the built-in theme.

`cmd.style.ref("GroupName")` keeps a live reference to a group: changing the group updates existing elements on the next redraw. `cmd.style.create(name, definition)` creates or updates one active group; a color property can be a palette name, hex value, or index, and booleans or `cmd.style.ref("OtherGroup")` reference the same property in another group. Omitted properties resolve to neutral defaults.

```lua
cmd.style.create("MyTab", { fg = "white", bg = "blue" })
cmd.style.create("MyActiveTab", {
    fg = cmd.style.ref("MyTab"),
    bg = "cyan",
    bold = true,
})
```

Themes carry named colors and roles as well as style groups; see [Lua configuration](configuration.md#styles-and-the-pty-border) for the default color vocabulary. `cmd.style.define_theme(name, colors, groups)` creates a theme or field-level merges into an existing one, without switching themes unless it is already active. `cmd.style.apply_theme(name)` applies that theme atomically; groups omitted by the theme keep their current definitions. Applying a theme does not remove custom groups. Invalid definitions warn at definition time and fall back rather than partially updating the active styles. The built-in config binds `<prefix> th` to a fuzzy picker over `cmd.style.themes()`.

## Bars

Bars are retained UI Elements created with:

```lua
cmd.ui.create({
    type = "bar",
    position = "top", -- or "bottom"
    content = node,
    style = style,
    visible = true,
})
```

A Bar occupies one row. At most two Bars can be created at either edge; visible Bars reserve rows in creation order from the edge inward, and hiding a Bar releases its row. Bar content must fit within one row; creating or updating a Bar with taller content raises a Lua error.

The Bar style fills its entire row, including empty cells, and is inherited by descendant Text nodes. A child inline style overrides only the fields it specifies; use `remove = { "bold" }` to remove an inherited inline modifier. A style-group reference resolves dynamically. A Bar handle can replace its root content with `bar.set("content", node)`, update its style with `bar.set("style", style)`, and control visibility with `bar.set("visible", bool)`, `show()`, `hide()`, or `toggle()`.

## Layouts

`ui.slices({ slices = N, items = { { index = 1, width = 4, content = child } } })` divides its allocated width into N proportional slices. `index` is one-based; each item's `width` is its number of consecutive slices. Gaps are allowed, but ranges cannot overlap or exceed N. Extra terminal columns are distributed proportionally across slices, and each child is clipped to its assigned range.

`ui.align({ content = child, horizontal = "left"|"center"|"right", fill = true, style = style })` positions its child within the allocated area. In a `row`, `fill = true` makes Align claim the remaining width even when its content is narrower; it is false by default. The Align style paints the allocated area when `fill` is true, or only the child area when false, and is inherited by its descendants. Update these properties with `align.set("fill", bool)` and `align.set("style", style)`.

Both are ordinary nestable Layout nodes; a row child can also use `size = "fill"` to request remaining space. `Text`, `row`, and `column` constructors return handles. Layout children may be auto-sized, fixed in terminal cells, or set to `"fill"` to share remaining space equally. `row` and `column` keep their child-array first argument and accept an optional second options table, such as `ui.row(children, { events = { { "TabSelected", callback } } })`.

## Element types

`ui.create` also supports `modal`, `popover`, `bottom_panel`, and `toast` alongside `drawer` and `bar`:

- **Drawer**: attached to the left or right edge; overlays the terminal view and may receive focus without changing shared PTY geometry.
- **Modal**: centered over the terminal panel, dims the background, takes focus when shown, and captures keys until hidden. Unhandled Escape dismisses it by default.
- **Popover**: positioned by `x` and `y` cell offsets in that panel, clamps to fit, and also captures keys.
- **Bottom Panel**: overlays the bottom of the panel rather than reserving rows.
- **Toast**: non-focusable and dismissed automatically after `duration` milliseconds (default 3000). Positions are `top_right`, `top_center`, `bottom_right`, and `bottom_center`.

All accept nested retained content, title, border, and border style.

```lua
local ui = cmd.ui
local dialog = ui.create({
    type = "modal",
    title = "Confirm",
    content = ui.column({ ui.text({ text = "Close this tab?" }) }),
    keys = {
        { key = "y", action = function(element)
            element.hide()
            cmd.tab.remove()
        end, desc = "Close this tab" },
    },
})
local menu = ui.create({
    type = "popover", x = 8, y = 2,
    content = ui.column({ ui.text({ text = "Actions" }) }),
})
local output = ui.create({
    type = "bottom_panel", height = 5,
    content = ui.column({ ui.text({ text = "Command output" }) }),
})
local notice = ui.create({
    type = "toast", position = "bottom_right", duration = 2500,
    content = ui.text({ text = "Saved" }),
})

cmd.key.bind("q", function() dialog.show() end) -- Modal and Popover focus automatically.
cmd.key.bind("m", function() menu.show() end)
cmd.key.bind("o", function() output.show() end)
cmd.key.bind("s", function() notice.show() end)
```

## Handle lifetime

UI handles follow Lua reachability: an Element is disposed after its handle becomes unreachable and Lua collects it; hiding an Element does not release it. Layouts and Elements keep their attached child nodes alive, while a detached node remains reusable as long as Lua retains its handle. Keep a handle in a Lua variable or table for as long as you intend to use it.

```lua
local active_dialog
cmd.event.on("WorkspaceChanged", function()
    if active_dialog then
        active_dialog.hide()
        active_dialog = nil
    end
    active_dialog = cmd.ui.create({
        type = "modal",
        content = cmd.ui.text({ text = g.active_workspace.name }),
        visible = true,
    })
end)
```

Assigning a replacement or `nil` makes the old handle eligible for Lua garbage collection; hiding an Element alone keeps it alive.

## Node events

Text, Layout, Slices, and Align nodes accept an `events` list of `{ names, callback, options? }` tuples. `names` is one event name or an array of names. `options` accepts the same scope keys as `cmd.event.on`, but not `await`. Each callback receives `(node, event)` and can mutate that node with `node.set(...)`. Global `cmd.event.on` handlers run before node-bound callbacks for the same event.

A callback can remove its own node, or any node inside a Layout or Slices, with `node.destroy()`: the node leaves its parent and its events stop, and later calls on the handle fail. Destroying an Align's content or an Element's content is refused; replace the content or hide the Element instead.

```lua
local ui = cmd.ui
local style = cmd.style
local leader = ui.text({
    text = "",
    style = style.ref("Bar.Leader"),
    events = {
        { { "LeaderModeChanged", "ClientLoaded" }, function(self, event)
            self.set("text", global.leader_mode and "LEADER" or "")
        end },
    },
})
local indicator = ui.align({
    content = leader,
    horizontal = "right",
    style = style.ref("Bar.Leader"),
    events = {
        { { "LeaderModeChanged", "ClientLoaded" }, function(self, event)
            self.set("style", style.ref(global.leader_mode and "Bar.LeaderActive" or "Bar.Leader"))
        end },
    },
})
```

## Keys, paste, and lifecycle hooks

Focusable UI Elements may provide direct `keys` bindings as an array of `{ key, action, desc? }` entries, an `on_key(element, key)` fallback for otherwise-unbound keys, and an `on_paste(element, text)` callback for a complete paste payload.

`key` uses Neovim notation and must represent one direct key; `action(element, key)` runs when it is pressed. Direct bindings run before `on_key`. The callback's `key.key` is Neovim notation and `key.ctrl`, `key.alt`, and `key.shift` report modifiers; `key.text` is the printable character after Shift is applied, or `nil` for command keys such as Ctrl-I. Use `key.key` and the modifier fields for command combinations.

Modal elements show a bottom key legend when at least one binding has a `desc`; entries without descriptions still work but do not appear in the legend. Replacing a `keys` array replaces all local bindings. A capturing Modal or Popover consumes unhandled keys and paste; non-capturing Elements can let unhandled paste reach the PTY. Paste while Leader mode is active is swallowed, and key input remains with the global sequence dispatcher. When the PTY is focused, paste is sent as text, wrapped in bracketed-paste markers only when the terminal application has enabled that mode. A no-op function consumes a local binding; omitting a key removes it. Setters such as `status.set("text", "Updated")` and `drawer.set("border", "double")` invalidate the retained UI and schedule a coalesced redraw. See the [keybind system](../architecture/keybind-system.md) for dispatch precedence.

Elements may also define `on_focus(element)`, `on_blur(element)`, `on_show(element)`, and `on_hide(element)` lifecycle callbacks, either in `cmd.ui.create` options or with `element.set("on_focus", callback)` (set a callback to `nil` to clear it). They run after the current Lua callback finishes and receive the Element handle. Hooks fire only on state transitions: initial `visible = true` counts as shown, showing a Modal or Popover fires `on_show` before `on_focus`, and hiding a focused Element fires `on_blur` before `on_hide`. When hiding a Modal or Popover restores focus to another Element, that Element receives `on_focus`. Bars and Toasts support `on_show` and `on_hide`, but cannot receive focus callbacks. Toast expiry fires `on_hide`.

## Mouse events

Every Element and node receives pointer events, and each event goes to exactly one target: the deepest Text, Layout, Slices, or Align node under the pointer, or the Element itself where no node covers the cell. Events that reach a target never pass to anything underneath it. A target without an `on_mouse` callback consumes the event and does nothing, and the PTY never sees it. An Element's own `on_mouse` therefore runs only on cells its content nodes do not cover, such as borders and gaps in a Layout.

Set the callback in `cmd.ui.create` options for an Element, or with `node.set("on_mouse", callback)` for any node (set `nil` to clear it). The callback receives `(target, event)`, where `target` is the handle that received the event and `event` has these fields:

- `kind`: `"press"`, `"release"`, `"drag"`, `"move"`, or `"scroll"`.
- `button`: `"left"`, `"middle"`, or `"right"` for press, release, and drag events.
- `direction`: `"up"`, `"down"`, `"left"`, or `"right"` for scroll events.
- `modifiers`: `shift`, `alt`, and `ctrl` booleans.
- `row` and `column`: zero-based coordinates relative to the receiving node or Element area.

Mouse callbacks queue runtime commands the same way key callbacks do.

```lua
local count = 0
local counter = cmd.ui.text({ text = "0" })
counter.set("on_mouse", function(node, event)
    if event.kind == "scroll" then
        count = count + (event.direction == "up" and 1 or -1)
        node.set("text", tostring(count))
    end
end)
```

Events that no UI target claims go to the focused tab, and only when it is not captured by a focused Modal or Popover:

- Press, release, scroll, and motion are sent to the PTY as SGR mouse reports, but only while the application has enabled the matching mouse mode (`?1000`, `?1002`, `?1003`). Otherwise they are dropped. Motion is sent only with `?1003`.
- Drag is sent to the PTY when the application has enabled drag reporting (`?1002` or `?1003`). Otherwise it selects text in the pane. The selection is highlighted and copied to the system clipboard on release.
- Any click clears the selection. So does new output for the active tab and switching tabs.

Zmux captures the mouse, so the terminal's own selection needs the terminal's Shift override. While Leader mode is active, a click outside the which-key popup closes it, and a click inside it does nothing. Both consume the click.

The default top Bar switches to a tab when its label receives a left press.

## Custom Drawer example

The built-in Workspace Drawer has been removed; this minimal example creates a custom informational drawer:

```lua
local ui = cmd.ui
local status = ui.text({ text = "Ready" })
local drawer = ui.create({
    type = "drawer",
    side = "right",
    width = "auto",
    title = "Status",
    border = "rounded",
    content = ui.column({ status }),
    keys = {
        { key = "r", action = function(element, key)
            status.set("text", "Handled " .. key.key)
        end },
        { key = "q", action = function(element)
            element.hide()
        end },
    },
})

cmd.key.bind("ui", function()
    drawer.show()
    drawer.focus()
end, { desc = "Show status drawer" })
```
