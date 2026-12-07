-- Built-in configuration. LuaLS types come from lua/zmux.lua.
--
opt.config_version = 1
-- The cursor shape used while the PTY is focused: "block", "underline", or
-- "bar".
opt.cursor_shape = "block"
-- Where clipboard writes go: "on" writes both the local system clipboard
-- and OSC 52 to the outer terminal (so copying works over SSH), "external"
-- only OSC 52, "off" only the local system clipboard.
opt.set_clipboard = "on"
-- How application clipboard-read requests are answered: "both" queries the
-- outer terminal first and falls back to the last copied text, "request"
-- only queries, "buffer" only uses the last copied text, "off" ignores them.
opt.get_clipboard = "both"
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

-- Bars are ordinary retained UI Elements. The layouts below mirror the
-- ui/bars modules shipped in the example config installed by
-- `zmux config init`.
local ui = cmd.ui
local style = cmd.style
local row = ui.row
local align = ui.align
local text = ui.text
local slices = ui.slices
local create = ui.create

---@class ZmuxTabNode: ZmuxTextHandle
---@field tab_id string
---@type ZmuxTabNode[]
local tab_items = {}

---@param tab ZmuxTab
local function tab_text(tab)
	local p = tab.previous and "P" or ""
	local label = tab.name or tab.process or ""
	local title = string.format(" %d%s:%s ", tab.index, p, label)
	return title
end

local function find_tab_node(tab_id)
	for _, node in ipairs(tab_items) do
		if node.tab_id == tab_id then
			return node
		end
	end
end

local function find_tab(tab_id)
	for _, tab in ipairs(g.tabs or {}) do
		if tab.id == tab_id then
			return tab
		end
	end
end

local function create_tab_node(tab)
	local node = text({
		text = tab_text(tab),
		style = style.ref(tab.selected and "Bar.TabActive" or "Bar.Tab"),
		events = {
			{
				{ "TabClosed" },
				function(self, _)
					self.destroy()
					for index, tabtab in ipairs(tab_items) do
						if tabtab.tab_id == tab.id then
							table.remove(tab_items, index)
							break
						end
					end
				end,
				{ tab = tab.id },
			},
			{
				{ "TabRenamed" },
				function(self, _)
					local t = find_tab(tab.id)
					self.set("text", tab_text(t))
				end,
				{ tab = tab.id },
			},
			{
				{ "TabSelected" },
				function(self, event)
					local t = g.tabs[tab.index]
					self.set("text", tab_text(t))
					if event.tab_id == tab.id then
						self.set("style", style.ref("Bar.TabActive"))
					else
						self.set("style", style.ref("Bar.Tab"))
					end
				end,
			},
		},
	})
	---@cast node ZmuxTabNode
	node.tab_id = tab.id
	return node
end

-- Tabs are keyed by stored index, so walk them in ascending index order.
---@param tabs_by_index table<integer, ZmuxTab>
---@return ZmuxTab[]
local function ordered_tabs(tabs_by_index)
	local indices = {}
	for tab in pairs(tabs_by_index) do
		table.insert(indices, tab)
	end
	table.sort(indices)
	local ordered = {}
	for _, tab in ipairs(indices) do
		table.insert(ordered, tabs_by_index[tab])
	end
	return ordered
end

---@param tab_id integer
---@return integer|nil
local function index_of_tab(tab_id)
	for _, tab in pairs(g.tabs or {}) do
		if tab.id == tab_id then
			return tab.index
		end
	end
end

local function rebuild_tabs(self, _)
	tab_items = {}
	for _, tab in ipairs(ordered_tabs(g.tabs or {})) do
		table.insert(tab_items, create_tab_node(tab))
	end
	self.set("children", tab_items)
end

local function add_tab(self, event)
	for _, tab in pairs(g.tabs or {}) do
		if tab.id == event.tab_id and not find_tab_node(tab.id) then
			local node = create_tab_node(tab)
			-- Place the new node after every existing node with a lower stored index.
			local position = 1
			for _, existing in ipairs(tab_items) do
				local existing_index = index_of_tab(existing.tab_id)
				if existing_index and existing_index < tab.index then
					position = position + 1
				end
			end
			table.insert(tab_items, position, node)
			self.set("children", tab_items)
			return
		end
	end
end

local tabs = row({}, {
	events = {
		{ { "ConfigLoaded", "SessionChanged", "WorkspaceChanged" }, rebuild_tabs },
		{ "TabCreated", add_tab },
	},
})

local leader = align({
	content = text({
		text = "",
		events = {
			{
				"LeaderModeChanged",
				function(self, event)
					self.set("text", event.active and "LEADER" or "")
				end,
			},
		},
	}),
	horizontal = "right",
	style = style.ref("Bar.Leader"),
	events = {
		{
			"LeaderModeChanged",
			function(self, event)
				self.set("style", style.ref(event.active and "Bar.LeaderActive" or "Bar.Leader"))
			end,
		},
	},
})

-- Divide the top Bar into three equal regions: tabs use the first two, and
-- the leader indicator occupies the rightmost one and aligns to its right edge.
local top_content = slices({
	slices = 4,
	items = {
		{ index = 1, width = 3, content = tabs },
		{ index = 4, width = 1, content = leader, style = style.ref("Bar.Leader") },
	},
})

--- Top Bar: tabs, leader indicator
local top_bar = create({
	type = "bar",
	position = "top",
	content = top_content,
	style = style.ref("Bar"),
	visible = true,
})

-- The bottom Bar uses the same two-thirds/one-third split for status and
-- session/terminal information.
local bottom_content = ui.slices({
	slices = 3,
	items = {
		-- status text
		{
			index = 2,
			width = 2,
			content = ui.align({
				content = ui.text({
					text = "",
					events = {
						{
							{
								"ConfigLoaded",
								"ClientLoaded",
								"LastErrorChanged",
								"SessionCreated",
								"SessionChanged",
								"SessionClosed",
								"WorkspaceChanged",
								"TabCreated",
								"TabClosed",
								"TabSelected",
								"TerminalInfoChanged",
								"ProcessExited",
							},
							function(self, _)
								if g.last_error then
									self.set("text", string.format(" Error: %s ", g.last_error))
									elseif not g.active_tab then
										self.set("text", " No active tab ")
									else
										local status = g.active_tab.running and "running" or "exited"
										local name = g.active_tab.name or g.active_tab.process or ""
										self.set("text", string.format(" %s · %s ", name, status))
									end
							end,
						},
					},
				}),
				horizontal = "right",
			}),
		},
		-- session text
		{
			index = 1,
			width = 1,
			content = ui.align({
				content = ui.text({
					text = "",
					events = {
						{
							{
								"SessionChanged",
								"SessionRenamed",
								"ConfigLoaded",
								"WorkspaceChanged",
								"WorkspaceRenamed",
							},
							function(self, _)
								local ws = g.active_workspace and g.active_workspace.name or ""
								local ses = g.session and g.session.name or ""
								local txt = string.format("%s:%s", ses, ws)
								self.set("text", txt)
							end,
						},
					},
				}),
				horizontal = "left",
			}),
		},
	},
})

local bottom_bar = ui.create({
	type = "bar",
	position = "bottom",
	content = bottom_content,
	style = style.ref("Bar"),
	visible = true,
	events = {
		{
			{ "ClientLoaded", "ConfigLoaded", "LastErrorChanged" },
			function(self, _)
				self.set("style", style.ref(g.last_error and "Bar.Error" or "Bar"))
			end,
		},
	},
})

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

-- Example: a custom drawer element. Defining an element creates it; it is
-- hidden until focused.
-- local message = ui.text({ text = "Hello from your custom drawer!" })
-- local drawer = ui.create({
-- 	type = "drawer",
-- 	side = "left",
-- 	width = 36,
-- 	border = "quadrant_inside",
-- 	content = ui.column({ message }),
-- 	keys = {
-- 		{ key = "q", action = function(element)
-- 			element.hide()
-- 		end },
-- 	},
-- })
--
-- -- Press the configured leader, then "ui" to open and focus the drawer.
-- cmd.key.bind("ui", function()
-- 	drawer.focus() -- Also shows it if it's hidden.
-- end, { desc = "Open custom drawer" })
