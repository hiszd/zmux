local iname = "tab"
local pre = "t"
-- Tab
local tab = {
	{
		keys = pre .. "c",
		desc = "Create a " .. iname,
		run = function()
			cmd.tab.create()
		end,
	},
	{
		keys = pre .. "x",
		desc = "Close the focused " .. iname,
		run = function()
			cmd.tab.remove()
		end,
	},
	{
		keys = "n",
		desc = "Focus the next " .. iname,
		run = function()
			cmd.tab.next()
		end,
	},
	{
		keys = "p",
		desc = "Focus the previous " .. iname,
		run = function()
			cmd.tab.previous()
		end,
	},
	{
		keys = pre .. "r",
		desc = "Rename the " .. iname,
		run = function()
			cmd.ui.input({
				value = g.active_tab.name,
				keys = {},
			}, function(name)
				if name then
					cmd.tab.update({ id = g.active_tab.id, name = name })
				end
			end)
		end,
	},
	{
		keys = "l",
		desc = "Switch to last " .. iname,
		run = function()
			cmd.tab.last()
		end,
	},
}
for index = 1, 9 do
	local tab_index = index
	table.insert(tab, {
		keys = tostring(index),
		run = function()
			cmd.tab.focus({ index = tab_index })
		end,
		desc = "Select " .. iname .. " " .. tab_index,
	})
end

iname = "workspace"
pre = "w"
-- Workspace
local workspace = {
	{
		keys = pre .. "c",
		desc = "Create a " .. iname,
		run = function()
			cmd.workspace.ui.create()
		end,
	},
	{
		keys = pre .. "x",
		desc = "Close focused " .. iname,
		run = function()
			cmd.workspace.remove()
		end,
	},
	{
		keys = pre .. "n",
		desc = "Focus the next " .. iname,
		run = function()
			cmd.workspace.next()
		end,
	},
	{
		keys = pre .. "p",
		desc = "Focus the previous " .. iname,
		run = function()
			cmd.workspace.previous()
		end,
	},
	{
		keys = pre .. "e",
		desc = "Edit the focused " .. iname,
		run = function()
			cmd.workspace.ui.edit()
		end,
	},
	{
		keys = pre .. "w",
		desc = "Pick a " .. iname,
		run = function()
			cmd.workspace.ui.pick()
		end,
	},
	{
		keys = pre .. "l",
		desc = "Switch to the last " .. iname,
		run = function()
			cmd.workspace.last()
		end,
	},
}

iname = "session"
pre = "s"
-- Session
local session = {
	{
		keys = pre .. "c",
		desc = "Create a " .. iname,
		run = function()
			cmd.session.ui.create()
		end,
	},
	{
		keys = pre .. "x",
		desc = "Close focused " .. iname,
		run = function()
			cmd.session.remove()
		end,
	},
	{
		keys = pre .. "e",
		desc = "Edit the focused " .. iname,
		run = function()
			cmd.session.ui.edit()
		end,
	},
	{
		keys = pre .. "s",
		desc = "Pick a " .. iname,
		run = function()
			cmd.session.ui.pick()
		end,
	},
	{
		keys = pre .. "d",
		desc = "Detach from the current " .. iname,
		run = function()
			cmd.client.detach()
		end,
	},
	{
		keys = pre .. "l",
		desc = "Switch to the last " .. iname,
		run = function()
			cmd.session.last()
		end,
	},
}

iname = "option"
pre = "o"
local option = {
	{
		keys = pre .. "t",
		desc = "Choose a theme",
		run = function()
			cmd.ui.pick.item(cmd.style.themes(), function(theme)
				if theme then
					cmd.style.apply_theme(theme)
				end
			end)
		end,
	},
	{
		keys = pre .. "h",
		desc = "Notification history",
		run = function()
			cmd.ui.show_notifications()
		end,
	},
	{
		keys = pre .. "r",
		desc = "Reload config",
		run = function()
			cmd.config.reload()
		end,
	},
}

iname = "misc"
pre = "m"
--- Miscellaneous
local misc = {
	{
		keys = "<C-x>",
		desc = "Stop the background process",
		run = function()
			cmd.server.stop()
		end,
	},
}

local all = cmd.util.merge(tab, workspace, session, option, misc)
for _, b in ipairs(all) do
	cmd.key.bind(b.keys, b.run, { desc = b.desc })
end
