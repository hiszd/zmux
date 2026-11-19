-- Embedded Lua API defaults. Rust registers low-level primitives; this file
-- composes them into behaviors that user configuration may replace.

local ui = cmd.ui
local style = cmd.style

-- Color names and semantic roles live in the first table. Builtin ANSI names
-- (red, gray, reset, ...) are provided by Rust and can be overridden here.
style.define_theme("default", {
	primary = "#89b4fa",
	secondary = "#cba6f7",
	accent = "#94e2d5",
	background = "#1e1e2e",
	foreground = "#cdd6f4",
	muted = "#6c7086",
	success = "#a6e3a1",
	warning = "#f9e2af",
	error = "#f38ba8",
	info = "#89b4fa",
	highlight = "#f9e2af",
	disabled = "#585b70",
	grey = "gray",
	dark_grey = "dark_gray",
}, {
	["Pty.Border"] = {},
	Bar = { fg = "foreground", bg = "background" },
	["Bar.Tab"] = { fg = "muted" },
	["Bar.TabActive"] = { fg = "background", bg = "accent", bold = true },
	["Bar.Leader"] = { fg = "foreground", bg = "secondary" },
	["Bar.LeaderActive"] = { fg = "background", bg = "warning", bold = true },
	["Bar.Status"] = { fg = "foreground", bg = "background" },
	["Bar.Error"] = { fg = "error", bg = "background" },
	["Modal.Border"] = {},
	["Modal.Background"] = { fg = "foreground", bg = "background" },
	["Modal.Query"] = { fg = "highlight", bg = "background" },
	["Modal.Selected"] = { fg = "background", bg = "primary", bold = true },
	["Modal.Input"] = {
		fg = style.ref("Modal.Selected"),
		bg = style.ref("Modal.Selected"),
		reverse = true,
		bold = true,
	},
	["Modal.Item"] = { fg = "foreground", bg = "background" },
	["Modal.Footer"] = { fg = "muted", bg = "background" },
	["Toast.Border"] = { fg = "muted", bg = "reset" },
	["Toast.Background"] = { fg = "muted", bg = "reset" },
	["Notify.Border"] = { fg = "muted", bg = "reset" },
	["Notify.Background"] = { fg = "muted", bg = "reset" },
	["Notify.Info"] = { fg = "info" },
	["Notify.Success"] = { fg = "success" },
	["Notify.Warn"] = { fg = "warning" },
	["Notify.Err"] = { fg = "error", bold = true },
	["Warning.Key"] = { fg = "warning", bold = true },
	["Warning.Reload"] = { fg = "warning", bold = true },
	["WhichKey.Border"] = { fg = "primary" },
	["WhichKey.Background"] = { bg = "background" },
	["WhichKey.Header"] = { fg = "muted" },
	["WhichKey.Prefix"] = { fg = "accent", bold = true },
	["WhichKey.Footer"] = { fg = "muted" },
	["WhichKey.Key"] = { fg = "warning", bold = true },
	["WhichKey.Description"] = { fg = "foreground" },
})
style.apply_theme("default")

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

local function adjacent_index(items, direction)
	if #items < 2 then
		return nil
	end
	local current = 1
	for index, item in ipairs(items) do
		if item.selected then
			current = index
			break
		end
	end
	return (current + direction - 1) % #items + 1
end

-- Warn instead of silently ignoring a focus request for an index that is not in use.
local focus_tab = cmd.tab.focus
cmd.tab.focus = function(options)
	local index = options.index
	if index ~= nil and g.tabs ~= nil and index ~= 0 and g.tabs[index] == nil then
		cmd.ui.notify(string.format("Tab %d does not exist in this Workspace", index), { level = "warn" })
		return
	end
	focus_tab(options)
end

cmd.tab.next = function()
	local items = ordered_tabs(g.tabs or {})
	local index = adjacent_index(items, 1)
	if index then
		cmd.tab.focus({ index = items[index].index })
	end
end
cmd.tab.previous = function()
	local items = ordered_tabs(g.tabs or {})
	local index = adjacent_index(items, -1)
	if index then
		cmd.tab.focus({ index = items[index].index })
	end
end
cmd.workspace.next = function()
	local items = g.workspaces or {}
	local index = adjacent_index(items, 1)
	if index then
		cmd.workspace.focus({ id = items[index].id })
	end
end
cmd.workspace.previous = function()
	local items = g.workspaces or {}
	local index = adjacent_index(items, -1)
	if index then
		cmd.workspace.focus({ id = items[index].id })
	end
end

cmd.ui.pick = require("zmux.ui.pick")
local workspace_ui = require("zmux.ui.workspace")
cmd.workspace.ui.create = workspace_ui.create
cmd.workspace.ui.edit = workspace_ui.edit
cmd.workspace.ui.pick = workspace_ui.pick
local tab_ui = require("zmux.ui.tab")
cmd.tab.ui.edit = tab_ui.edit
local input_ui = require("zmux.ui.input")
cmd.ui.input = input_ui.open
local session_ui = require("zmux.ui.session")
cmd.session.ui.create = session_ui.create
cmd.session.ui.edit = session_ui.edit
cmd.session.ui.pick = session_ui.pick
local notifications = require("zmux.ui.notifications")
cmd.ui.show_notifications = notifications.show
local util = require("zmux.util")
cmd.util = util

local notification_styles = {
	info = "Notify.Info",
	success = "Notify.Success",
	warn = "Notify.Warn",
	err = "Notify.Err",
}

function cmd.ui.notify(content, options)
	options = options or {}
	assert(type(options) == "table", "notification options must be a table")

	local level = options.level or "info"
	local notification_style = notification_styles[level]
	assert(notification_style, "notification level must be 'info', 'success', 'warn', or 'err'")

	local content_node
	if type(content) == "string" then
		notifications.record(content)
		content_node = ui.text({ text = content })
	elseif type(content) == "table" and type(content.__zmux_ui_node) == "number" then
		content_node = content
	else
		error("notification content must be a string or UI node")
	end

	local durations = opt.notify and opt.notify.durations or {}
	local duration = options.duration
	if duration == nil then
		duration = durations[level]
		if duration == nil then
			duration = durations.info
		end
		if duration == nil then
			duration = 3000
		end
	end

	ui.create({
		type = "toast",
		position = "top_right",
		duration = duration,
		border = "rounded",
		border_style = style.ref("Notify.Border"),
		style = style.ref("Notify.Background"),
		content = ui.align({
			content = content_node,
			style = style.ref(notification_style),
		}),
		visible = true,
	})
end
