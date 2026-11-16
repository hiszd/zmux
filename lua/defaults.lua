-- Embedded Lua API defaults. Rust registers low-level primitives; this file
-- composes them into behaviors that user configuration may replace.

local ui = cmd.ui
local style = cmd.style

style.define_theme("default", {
	["Pty.Border"] = {},
	Bar = { fg = "gray", bg = "black" },
	["Bar.Tab"] = { fg = "gray" },
	["Bar.TabActive"] = { fg = "black", bg = "cyan", bold = true },
	["Bar.Leader"] = { fg = "gray", bg = "blue" },
	["Bar.LeaderActive"] = { fg = "black", bg = "yellow", bold = true },
	["Bar.Status"] = { fg = "gray", bg = "black" },
	["Bar.Error"] = { fg = "red", bg = "black" },
	["Modal.Border"] = {},
	["Modal.Background"] = { fg = "gray", bg = "black" },
	["Modal.Query"] = { fg = "yellow", bg = "black" },
	["Modal.Selected"] = { fg = "black", bg = "cyan", bold = true },
	["Modal.Input"] = {
		fg = style.ref("Modal.Selected"),
		bg = style.ref("Modal.Selected"),
		reverse = true,
		bold = true,
	},
	["Modal.Item"] = { fg = "white", bg = "black" },
	["Modal.Footer"] = { fg = "gray", bg = "black" },
	["Toast.Border"] = { fg = "gray", bg = "reset" },
	["Toast.Background"] = { fg = "gray", bg = "reset" },
	["Notify.Border"] = { fg = "gray", bg = "reset" },
	["Notify.Background"] = { fg = "gray", bg = "reset" },
	["Notify.Info"] = { fg = "cyan" },
	["Notify.Success"] = { fg = "green" },
	["Notify.Warn"] = { fg = "yellow" },
	["Notify.Err"] = { fg = "red", bold = true },
	["Warning.Key"] = { fg = "yellow", bold = true },
	["Warning.Reload"] = { fg = "yellow", bold = true },
	["WhichKey.Border"] = { fg = "cyan" },
	["WhichKey.Background"] = { bg = "black" },
	["WhichKey.Header"] = { fg = "gray" },
	["WhichKey.Prefix"] = { fg = "cyan", bold = true },
	["WhichKey.Footer"] = { fg = "gray" },
	["WhichKey.Key"] = { fg = "yellow", bold = true },
	["WhichKey.Description"] = { fg = "white" },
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
cmd.ui.workspace_create = workspace_ui.create
cmd.ui.workspace_edit = workspace_ui.edit
cmd.ui.workspace_pick = workspace_ui.pick
local tab_ui = require("zmux.ui.tab")
cmd.ui.tab_edit = tab_ui.edit
local input_ui = require("zmux.ui.input")
cmd.ui.input = input_ui.open
local session_ui = require("zmux.ui.session")
cmd.ui.session_create = session_ui.create
cmd.ui.session_edit = session_ui.edit
cmd.ui.session_pick = session_ui.pick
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
