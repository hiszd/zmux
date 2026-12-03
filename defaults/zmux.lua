-- Built-in configuration. LuaLS types come from lua/zmux.lua.
--
opt.config_version = 1
-- The cursor shape used while the PTY is focused: "block", "underline", or
-- "bar".
opt.cursor_shape = "block"
-- Watch this config file for changes while attached; disabled by default.
opt.live_reload = false
-- Shell executable for newly created sessions. If omitted, $SHELL is used
-- on Unix; on Windows zmux prefers pwsh, then powershell, then cmd.exe.
-- This default is only set on Unix so the platform fallback owns Windows.
if package.config:sub(1, 1) ~= "\\" then
	opt.default_shell = "/usr/bin/fish"
end
-- The key that starts a key-binding sequence, in Neovim key notation.
opt.prefix_key = "<C-Space>"
-- Time in milliseconds to wait for the next key in a sequence. Set to zero to
-- keep waiting indefinitely.
opt.sequence_timeout_ms = 700

-- Style the PTY border with any Ratatui preset, or set it to "none" to use
-- the full panel for terminal cells. border_style accepts a ZmuxStyle table.
opt.ui.pty.border = "plain"
-- opt.ui.pty.border = "none"
-- opt.ui.pty.border = "rounded"
-- opt.ui.pty.border_style = { fg = "cyan", bold = true }
-- The which-key popup can use at most this many columns. Its default is 7.
opt.ui.which.maxcolumns = 7
-- The which-key popup height can be a percentage string or a row count. The
-- effective value is always clamped to 60% of the terminal height.
opt.ui.which.maxheight = "60%"

-- Bars are ordinary retained UI Elements. Their rows reserve space only while
-- visible, and their child Layouts can be changed in event callbacks.
local ui = cmd.ui
local style = cmd.style
local tabs = ui.row({})
local leader_text = ui.text({
	text = "",
	style = style.ref("Bar.Leader"),
})
local top_content = ui.slices({
	slices = 3,
	items = {
		{ index = 1, width = 2, content = tabs },
		{ index = 3, width = 1, content = ui.align({ content = leader_text, horizontal = "right" }) },
	},
})
local status_text = ui.text({ text = "" })
local session_label = ui.text({ text = "" })
local session_text = ui.align({ content = session_label, horizontal = "right" })
local bottom_content = ui.slices({
	slices = 3,
	items = {
		{ index = 1, width = 2, content = status_text },
		{ index = 3, width = 1, content = session_text },
	},
})
local bars = {
	top = cmd.ui.create({
		type = "bar",
		position = "top",
		content = top_content,
		style = style.ref("Bar"),
		visible = true,
	}),
	bottom = cmd.ui.create({
		type = "bar",
		position = "bottom",
		content = bottom_content,
		style = style.ref("Bar.Status"),
		visible = true,
	}),
}

local tab_nodes = {}

-- Tabs are keyed by stored index, so walk them in ascending index order.
local function ordered_tabs(tabs_by_index)
	local indices = {}
	for index in pairs(tabs_by_index) do
		table.insert(indices, index)
	end
	table.sort(indices)
	local ordered = {}
	for _, index in ipairs(indices) do
		table.insert(ordered, tabs_by_index[index])
	end
	return ordered
end
-- Update the Tab row only on events that can change its contents or order.
local function update_tabs()
	local tab_items = {}
	local active_tabs = {}
	for _, tab in ipairs(ordered_tabs(g.tabs)) do
		local node = tab_nodes[tab.id]
		if not node then
			node = ui.text({ text = "" })
			tab_nodes[tab.id] = node
			local tab_id = tab.id
			node.set("on_mouse", function(_, event)
				if event.kind == "press" and event.button == "left" then
					cmd.tab.focus({ id = tab_id })
				end
			end)
		end
		table.insert(tab_items, node)
		active_tabs[tab.id] = true
		local label = tab.name or tab.process
		node.set("text", label and string.format(" %d %s ", tab.index, label) or string.format(" %d ", tab.index))
		node.set("style", style.ref(tab.selected and "Bar.TabActive" or "Bar.Tab"))
	end
	for id in pairs(tab_nodes) do
		if not active_tabs[id] then
			tab_nodes[id] = nil
		end
	end
	tabs.set("children", tab_items)
end
cmd.event.on({
	"ClientLoaded",
	"SessionChanged",
	"WorkspaceChanged",
	"TabCreated",
	"TabClosed",
	"TabSelected",
	"TerminalInfoChanged",
}, update_tabs)

-- The leader indicator and top Bar background depend only on leader mode.
local function update_leader()
	leader_text.set("text", g.leader_mode and " LEADER " or "")
	bars.top.set("style", style.ref(g.leader_mode and "Bar.LeaderActive" or "Bar.Leader"))
end
cmd.event.on({ "ClientLoaded", "LeaderModeChanged" }, update_leader)

-- Update the active-Tab line when its selection, process, or error changes.
local function update_status()
	if g.last_error then
		status_text.set("text", string.format(" Error: %s ", g.last_error))
	elseif not g.active_tab then
		status_text.set("text", " No active tab ")
	else
		local status = g.active_tab.running and "running" or "exited"
		status_text.set("text", string.format(" %s · %s ", g.active_tab.name or g.active_tab.process or "", status))
	end
	bars.bottom.set("style", style.ref(g.last_error and "Bar.Error" or "Bar.Status"))
end
cmd.event.on({
	"ClientLoaded",
	"LastErrorChanged",
	"SessionChanged",
	"WorkspaceChanged",
	"TabCreated",
	"TabClosed",
	"TabSelected",
	"TerminalInfoChanged",
	"ProcessExited",
}, update_status)

-- Session labels change when the active session changes; dimensions change on terminal resize.
local function update_session_info()
	local session = g.session and g.session.number or "?"
	session_label.set("text", string.format(" Session %s · %dx%d ", session, g.terminal.columns, g.terminal.rows))
end
cmd.event.on({
	"ClientLoaded",
	"SessionChanged",
	"TerminalResized",
}, update_session_info)

-- PreAttach hooks run after the TUI is initialized and before the Client attaches.
-- `args` contains raw command-line arguments (excluding the executable), and
-- `launch` holds the resolved startup target and settings.
--
-- Example: let `zmux new` choose an existing Session before attaching.
-- cmd.event.on("PreAttach", function()
-- 	if args[1] ~= "new" or launch.session ~= nil then
-- 		return
-- 	end
-- 	cmd.ui.pick.item({ "work", "personal" }, function(session)
-- 		if session then
-- 			launch.session = session
-- 			launch.create_if_missing = false
-- 		end
-- 	end)
-- end, { await = true })
--
-- ClientLoaded runs after queued startup commands have settled and before the
-- first normal frame. Commands here are applied before that frame is drawn.
-- cmd.event.on("ClientLoaded", function()
-- 	if launch.command == "new" then
-- 		cmd.tab.create()
-- 	end
-- end)

-- Tab
for index = 1, 9 do
	local tab_index = index
	cmd.key.bind(tostring(index), function()
		cmd.tab.focus({ index = tab_index })
	end, {
		desc = "Select tab " .. tab_index,
	})
end
cmd.key.bind("tc", function()
	cmd.tab.create()
end, { desc = "Create a tab" })
cmd.key.bind("tx", function()
	cmd.tab.remove()
end, { desc = "Close the focused tab" })
cmd.key.bind("n", function()
	cmd.tab.next()
end, { desc = "Focus the next tab" })
cmd.key.bind("p", function()
	cmd.tab.previous()
end, { desc = "Focus the previous tab" })
cmd.key.bind("tc", function()
	cmd.tab.create()
end, { desc = "Create a tab" })

-- Workspace
cmd.key.bind("we", function()
	cmd.workspace.ui.edit()
end, { desc = "Edit the active workspace" })
cmd.key.bind("wn", function()
	cmd.workspace.next()
end, { desc = "Focus the next workspace" })
cmd.key.bind("wp", function()
	cmd.workspace.previous()
end, { desc = "Focus the previous workspace" })
cmd.key.bind("ww", function()
	cmd.workspace.ui.pick()
end, { desc = "Choose a workspace" })
cmd.key.bind("wc", function()
	cmd.workspace.ui.create()
end, { desc = "Create a workspace" })
cmd.key.bind("wx", function()
	cmd.workspace.remove()
end, { desc = "Close the active workspace" })

-- Session
cmd.key.bind("d", function()
	cmd.client.detach()
end, { desc = "Detach from the current session" })
cmd.key.bind("sp", function()
	cmd.session.ui.pick()
end, { desc = "Choose a session" })
cmd.key.bind("sc", function()
	cmd.session.ui.create()
end, { desc = "Create a session" })
cmd.key.bind("se", function()
	cmd.session.ui.edit()
end, { desc = "Edit the active session" })
cmd.key.bind("th", function()
	cmd.ui.pick.item(cmd.style.themes(), function(theme)
		if theme then
			cmd.style.apply_theme(theme)
		end
	end, { title = "Choose Theme" })
end, { desc = "Choose a style theme" })
cmd.key.bind("te", function()
	cmd.tab.ui.edit()
end, { desc = "Edit the active tab" })
cmd.key.bind("tn", function()
	cmd.ui.show_notifications()
end, { desc = "Show notification history" })

cmd.key.bind("<C-x>", function()
	cmd.server.stop()
end, { desc = "Stop the background process" })

local message = ui.text({ text = "Hello from your custom drawer!" })
local drawer = ui.create({
	type = "drawer",
	side = "left",
	width = 36,
	border = "quadrant_inside",
	content = ui.column({ message }),
	keys = {
		{ key = "q", action = function(element)
			element.hide()
		end },
	},
})

-- Press the configured leader, then "ui" to open and focus the drawer.
cmd.key.bind("ui", function()
	drawer.focus() -- Also shows it if it's hidden.
end, { desc = "Open custom drawer" })
