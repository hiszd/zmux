local ui = cmd.ui
local style = cmd.style
local text = require("zmux.ui.text")

local workspace_ui = {}
local active_dialog
local active_dialog_mode
local active_workspace_id

local function directory_name(path)
	local trimmed = path:gsub("[\\/]+$", "")
	return trimmed:match("([^\\/]+)$") or path
end

local function open_dialog(mode, workspace)
	local workspace_id = workspace and workspace.id
	if active_dialog then
		if active_dialog_mode == mode and active_workspace_id == workspace_id then
			return
		end
		active_dialog.hide()
	end

	local working_directory = workspace and workspace.working_directory
		or (g.active_workspace and g.active_workspace.working_directory)
		or launch.working_directory
	local current_name = workspace and workspace.name or nil
	local explicit_name = workspace and workspace.explicit_name ~= nil
	local name = workspace and workspace.explicit_name or ""
	local field = "directory"
	local editing_name = false

	local directory_text = ui.text({ text = "" })
	local name_text = ui.text({ text = "" })
	local footer = ui.text({ text = "" })
	local dialog

	local function update()
		directory_text.set("text", string.format(
			"%sDirectory: %s",
			field == "directory" and "> " or "  ",
			working_directory
		))
		directory_text.set("style", style.ref(field == "directory" and "Modal.Selected" or "Modal.Item"))

		local name_display = name
		if editing_name then
			name_display = name == "" and "▏" or name .. "▏"
		elseif name_display == "" then
			if mode == "edit" and explicit_name then
				name_display = "(keep current: " .. current_name .. ")"
			elseif mode == "edit" then
				name_display = "(derived from directory)"
			else
				name_display = "(automatic: " .. directory_name(working_directory) .. ")"
			end
		end
		name_text.set("text", string.format(
			"%sName (optional): %s",
			field == "name" and "> " or "  ",
			name_display
		))
		local name_group = editing_name and "Modal.Input"
			or (field == "name" and "Modal.Selected" or "Modal.Item")
		name_text.set("style", style.ref(name_group))
		footer.set("text", "Tab: next  Shift+Tab: previous  e: edit/select  Enter: save  Esc: cancel")
	end

	local function submit()
		local submitted_name = name:match("%S") and name or nil
		if mode == "create" then
			cmd.workspace.create({
				working_directory = working_directory,
				name = submitted_name,
			})
		else
			cmd.workspace.update({
				id = workspace_id,
				working_directory = working_directory,
				name = submitted_name,
			})
		end
		dialog.hide()
	end

	update()
	dialog = ui.create({
		type = "modal",
		title = mode == "create" and "Create Workspace" or "Edit Workspace",
		content = ui.column({ directory_text, name_text, footer }),
		on_hide = function(element)
			if active_dialog == element then
				active_dialog = nil
				active_dialog_mode = nil
				active_workspace_id = nil
			end
		end,
		on_key = function(_, key)
			if key.key == "<Esc>" then
				dialog.hide()
			elseif key.key == "<Tab>" or key.key == "<S-Tab>" then
				field = field == "directory" and "name" or "directory"
				editing_name = false
				update()
			elseif key.text == "e" and not editing_name then
				if field == "directory" then
					ui.pick.dir(working_directory, function(path)
						if path then
							working_directory = path
							update()
						end
					end)
				else
					editing_name = true
					update()
				end
			elseif key.key == "<CR>" then
				submit()
			elseif field == "name" and editing_name and key.key == "<BS>" then
				name = text.remove_last_character(name)
				update()
			elseif field == "name" and editing_name and key.text then
				name = name .. key.text
				update()
			end
		end,
		on_paste = function(_, text)
			if field == "name" and editing_name then
				name = name .. text
				update()
			end
		end,
	})
	active_dialog = dialog
	active_dialog_mode = mode
	active_workspace_id = workspace_id
	dialog.show()
end

function workspace_ui.create()
	open_dialog("create")
end

function workspace_ui.edit()
	local workspace = g.active_workspace
	if not workspace then
		ui.notify("There is no active Workspace to edit", { level = "err" })
		return
	end
	open_dialog("edit", workspace)
end

-- Opens the Workspace picker over a snapshot of `g.workspaces` taken now.
-- Choosing the active Workspace does nothing.
function workspace_ui.pick()
	local items = {}
	for _, workspace in ipairs(g.workspaces or {}) do
		items[#items + 1] = { label = workspace.name, value = workspace.id }
	end
	cmd.ui.pick.item(items, function(id)
		if id and not (g.active_workspace and g.active_workspace.id == id) then
			cmd.workspace.focus({ id = id })
		end
	end, { title = "Choose Workspace" })
end

return workspace_ui
