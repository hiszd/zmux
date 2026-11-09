local ui = cmd.ui

local notifications = {}
local active_dialog
local history = {}
local max_history = 100

function notifications.record(message)
	if type(message) ~= "string" then
		return
	end
	table.insert(history, 1, message)
	if #history > max_history then
		table.remove(history)
	end
end

local function message_lines(message, first_line, line_count, line_width)
	local wrapped = {}
	for line in (message .. "\n"):gmatch("(.-)\n") do
		local chunk = ""
		local characters = 0
		for character in line:gmatch("[^\128-\191][\128-\191]*") do
			if characters == line_width then
				wrapped[#wrapped + 1] = chunk
				chunk = ""
				characters = 0
			end
			chunk = chunk .. character
			characters = characters + 1
		end
		wrapped[#wrapped + 1] = chunk
	end

	local lines = {}
	for index = first_line, math.min(#wrapped, first_line + line_count - 1) do
		lines[#lines + 1] = wrapped[index]
	end
	if #lines == 0 then
		lines[1] = ""
	end
	return table.concat(lines, "\n"), #wrapped
end

function notifications.show()
	if active_dialog then
		active_dialog.show()
		return
	end

	local message = ui.text({ text = "" })
	local heading = ui.text({ text = "" })
	local footer = ui.text({ text = "" })
	local selected = 1
	local first_line = 1

	local function update()
		local total = #history
		local terminal = g.terminal or {}
		local max_lines = math.max(1, math.min(8, (terminal.rows or 24) - 7))
		local line_width = math.max(1, (terminal.columns or 80) - 6)
		local current = history[selected]
		heading.set("text", string.format("%d/%d  (newest first)", selected, total))
		if current then
			local content, total_lines = message_lines(current, first_line, max_lines, line_width)
			first_line = math.min(first_line, math.max(1, total_lines - max_lines + 1))
			if first_line > 1 then
				content = message_lines(current, first_line, max_lines, line_width)
			end
			message.set("text", content)
		else
			message.set("text", "No past notifications")
		end
		footer.set("text", "Up/Down: older/newer  PgUp/PgDn: scroll  q/Esc: close")
	end

	local function move_selection(direction)
		if #history == 0 then
			return
		end
		selected = math.max(1, math.min(#history, selected + direction))
		first_line = 1
		update()
	end

	update()
	active_dialog = ui.create({
		type = "modal",
		title = "Notification History",
		content = ui.column({ heading, message, footer }),
		on_hide = function(element)
			if active_dialog == element then
				active_dialog = nil
			end
		end,
		on_key = function(element, key)
			if key.key == "<Esc>" or key.text == "q" then
				element.hide()
			elseif key.key == "<Up>" or key.text == "k" then
				move_selection(1)
			elseif key.key == "<Down>" or key.text == "j" then
				move_selection(-1)
			elseif key.key == "<PageUp>" then
				first_line = math.max(1, first_line - 8)
				update()
			elseif key.key == "<PageDown>" then
				first_line = first_line + 8
				update()
			end
		end,
	})
	active_dialog.show()
end

return notifications
