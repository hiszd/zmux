local ui = cmd.ui
local text = require("zmux.ui.text")

local tab_ui = {}
local active_dialog
local active_tab_id

local function open_edit()
	local tab = g.active_tab
	if not tab then
		ui.notify("There is no active Tab to edit", { level = "err" })
		return
	end
	local tab_id = tab.id
	if active_dialog then
		if active_tab_id == tab_id then
			return
		end
		active_dialog.hide()
	end

	local name = tab.name or ""
	local name_text = ui.text({ text = "" })
	local footer = ui.text({ text = "" })
	local dialog

	local function update()
		name_text.set("text", "Name: " .. (name == "" and "▏" or name .. "▏"))
		footer.set("text", "Enter: save  Ctrl+Z: clear  Esc: cancel")
	end

	-- A blank name clears the custom name, so the Bar falls back to the process name.
	local function submit()
		cmd.tab.update({ id = tab_id, name = name:match("%S") and name or "" })
		dialog.hide()
	end

	update()
	dialog = ui.create({
		type = "modal",
		title = "Edit Tab",
		content = ui.column({ name_text, footer }),
		on_hide = function(element)
			if active_dialog == element then
				active_dialog = nil
				active_tab_id = nil
			end
		end,
		on_key = function(_, key)
			if key.key == "<Esc>" then
				dialog.hide()
			elseif key.key == "<CR>" then
				submit()
			elseif key.key == "<C-z>" then
				name = ""
				update()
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
	active_tab_id = tab_id
	dialog.show()
end

function tab_ui.edit()
	open_edit()
end

return tab_ui
