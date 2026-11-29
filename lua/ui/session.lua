local ui = cmd.ui
local text = require("zmux.ui.text")
local style = cmd.style

local session_ui = {}
local active_dialog
local active_dialog_mode
local active_session_number

local function directory_name(path)
	local trimmed = path:gsub("[\\/]+$", "")
	return trimmed:match("([^\\/]+)$") or path
end

local function open_create()
	local session_number = nil
	if active_dialog then
		if active_dialog_mode == "create" and active_session_number == session_number then
			return
		end
		active_dialog.hide()
	end

	local working_directory = (g.active_workspace and g.active_workspace.working_directory)
		or launch.working_directory
	local name = ""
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
			name_display = "(automatic: " .. directory_name(working_directory) .. ")"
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
		cmd.session.create({
			name = submitted_name,
			working_directory = working_directory,
		})
		dialog.hide()
	end

	update()
	dialog = ui.create({
		type = "modal",
		title = "Create Session",
		content = ui.column({ directory_text, name_text, footer }),
		on_hide = function(element)
			if active_dialog == element then
				active_dialog = nil
				active_dialog_mode = nil
				active_session_number = nil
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
		on_paste = function(_, pasted)
			if field == "name" and editing_name then
				name = name .. pasted
				update()
			end
		end,
	})
	active_dialog = dialog
	active_dialog_mode = "create"
	active_session_number = session_number
	dialog.show()
end

local function open_edit()
	if not (g.session) then
		ui.notify("There is no active Session to edit", { level = "err" })
		return
	end
	local session_number = g.session.number
	if active_dialog then
		if active_dialog_mode == "edit" and active_session_number == session_number then
			return
		end
		active_dialog.hide()
	end

	local name = (g.session and g.session.number) or ""
	local name_text = ui.text({ text = "" })
	local footer = ui.text({ text = "" })
	local dialog

	local function update()
		local name_display = name == "" and "▏" or name .. "▏"
		name_text.set("text", "Name: " .. name_display)
		footer.set("text", "Enter: save  Esc: cancel")
	end

	local function submit()
		if name:match("%S") then
			cmd.session.update({ name = name })
		end
		dialog.hide()
	end

	update()
	dialog = ui.create({
		type = "modal",
		title = "Edit Session",
		content = ui.column({ name_text, footer }),
		on_hide = function(element)
			if active_dialog == element then
				active_dialog = nil
				active_dialog_mode = nil
				active_session_number = nil
			end
		end,
		on_key = function(_, key)
			if key.key == "<Esc>" then
				dialog.hide()
			elseif key.key == "<CR>" then
				submit()
			elseif key.key == "<BS>" then
				name = text.remove_last_character(name)
				update()
			elseif key.text then
				name = name .. key.text
				update()
			end
		end,
		on_paste = function(_, pasted)
			name = name .. pasted
			update()
		end,
	})
	active_dialog = dialog
	active_dialog_mode = "edit"
	active_session_number = session_number
	dialog.show()
end

-- Opens the Session picker over summaries from `cmd.session.list()`, which is a
-- snapshot. Without a callback, the chosen Session is focused by stable id.
-- `opts.query` prefills the fuzzy input when it is a string.
function session_ui.pick(callback, opts)
	local items = {}
	for _, session in ipairs(cmd.session.list()) do
		items[#items + 1] = { label = session.name, value = session.id }
	end
	callback = callback or function(id)
		if id and not (g.session and g.session.id == id) then
			cmd.session.focus({ id = id })
		end
	end
	cmd.ui.pick.item(items, callback, {
		title = "Choose Session",
		query = opts and opts.query,
	})
end

function session_ui.create()
	open_create()
end

function session_ui.edit()
	open_edit()
end

return session_ui