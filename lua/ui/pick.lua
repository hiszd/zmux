local ui = cmd.ui
local style = cmd.style
local text = require("zmux.ui.text")

local pick = {}

local function item_label(item)
	if type(item) == "string" then
		return item, item
	end
	if type(item) ~= "table" then
		error("picker items must be strings or tables")
	end
	local label = item.label or item.text
	if type(label) ~= "string" then
		error("picker table items require a string 'label' or 'text'")
	end
	local value = item.value
	if value == nil then
		value = item
	end
	return label, value
end

local function matching_indices(entries, query)
	local needle = query:lower()
	local matches = {}
	for index, entry in ipairs(entries) do
		local candidate = entry.label:lower()
		local position = 1
		local score = 0
		local matched = true
		for character in needle:gmatch(".") do
			local found = candidate:find(character, position, true)
			if not found then
				matched = false
				break
			end
			score = score + found - position
			position = found + 1
		end
		if matched then
			if needle ~= "" and candidate:sub(1, #needle) == needle then
				score = score - #needle
			end
			matches[#matches + 1] = { index = index, score = score }
		end
	end
	table.sort(matches, function(left, right)
		if left.score == right.score then
			return left.index < right.index
		end
		return left.score < right.score
	end)
	local indices = {}
	for index, match in ipairs(matches) do
		indices[index] = match.index
	end
	return indices
end

local function update_picker(entries, selected, first_visible, query, row_nodes, query_text, footer, empty_text, footer_extra)
	local visible = matching_indices(entries, query)
	if #visible == 0 then
		selected = 0
		first_visible = 1
	else
		selected = math.max(1, math.min(selected, #visible))
		if selected < first_visible then
			first_visible = selected
		end
		if selected >= first_visible + #row_nodes then
			first_visible = selected - #row_nodes + 1
		end
	end

	query_text.set("text", "> " .. query)
	for row = 1, #row_nodes do
		local item_index = visible[first_visible + row - 1]
		local node = row_nodes[row]
		if item_index then
			local active = item_index == visible[selected]
			node.set("text", (active and "> " or "  ") .. entries[item_index].label)
			node.set("style", style.ref(active and "Modal.Selected" or "Modal.Item"))
		else
			node.set("text", "")
		end
	end
	if #visible == 0 and empty_text then
		row_nodes[1].set("text", empty_text)
		row_nodes[1].set("style", style.ref("Modal.Item"))
	end
	footer.set("text", string.format(
		"%d/%d  Up/Down: move  Enter: select  Esc: cancel%s",
		#visible,
		#entries,
		footer_extra or ""
	))
	return visible, selected, first_visible
end

function pick.item(items, callback, opts)
	assert(type(items) == "table", "picker items must be an array")
	assert(type(callback) == "function", "picker callback must be a function")
	local title = opts and opts.title or "Choose"
	local initial_query = opts and opts.query
	local query = type(initial_query) == "string" and initial_query or ""

	local entries = {}
	for _, item in ipairs(items) do
		local label, value = item_label(item)
		entries[#entries + 1] = { label = label, value = value }
	end
	if #entries == 0 then
		callback(nil)
		return
	end

	local selected = 1
	local visible = matching_indices(entries, query)
	local first_visible = 1
	local max_rows = math.min(8, #entries)
	local query_text = ui.text({ text = "" })
	local row_nodes = {}
	local children = { query_text }
	for index = 1, max_rows do
		row_nodes[index] = ui.text({ text = "" })
		children[#children + 1] = row_nodes[index]
	end
	local footer = ui.text({ text = "" })
	children[#children + 1] = footer

	local picker_element
	local completed = false
	local function finish(value)
		if completed then
			return
		end
		completed = true
		if picker_element then
			picker_element.hide()
		end
		picker_element = nil
		callback(value)
	end

	local function update()
		visible, selected, first_visible = update_picker(
			entries,
			selected,
			first_visible,
			query,
			row_nodes,
			query_text,
			footer
		)
	end

	update()
	picker_element = ui.create({
		type = "modal",
		title = title,
		content = ui.column(children),
		on_key = function(_, key)
			if key.key == "<Esc>" then
				finish(nil)
			elseif key.key == "<CR>" then
				local item_index = visible[selected]
				if item_index then
					finish(entries[item_index].value)
				end
			elseif key.key == "<Up>" then
				if #visible > 0 then
					selected = ((selected - 2) % #visible) + 1
				end
				update()
			elseif key.key == "<Down>" then
				if #visible > 0 then
					selected = (selected % #visible) + 1
				end
				update()
			elseif key.key == "<BS>" then
				query = text.remove_last_character(query)
				selected = 1
				update()
			elseif key.text then
				query = query .. key.text
				selected = 1
				update()
			end
		end,
		on_paste = function(_, text)
			query = query .. text
			selected = 1
			update()
		end,
	})
	picker_element.show()
end

local function path_entries(kind, directory, show_hidden)
	local entries = {}
	if kind == "dir" then
		entries[#entries + 1] = {
			label = "Use this directory: " .. directory,
			path = directory,
			select = true,
		}
	end

	local parent = cmd.fs.parent(directory)
	if parent then
		entries[#entries + 1] = {
			label = "../",
			path = parent,
			navigate = true,
		}
	end

	local children = cmd.fs.read_dir(directory, {
		dirs_only = kind == "dir",
		show_hidden = show_hidden,
	})
	table.sort(children, function(left, right)
		local left_lower = left.name:lower()
		local right_lower = right.name:lower()
		if left_lower == right_lower then
			return left.name < right.name
		end
		return left_lower < right_lower
	end)
	for _, entry in ipairs(children) do
		if entry.is_dir then
			entries[#entries + 1] = {
				label = entry.name .. "/",
				path = entry.path,
				navigate = true,
			}
		elseif kind == "file" and entry.is_file then
			entries[#entries + 1] = {
				label = entry.name,
				path = entry.path,
				select = true,
			}
		end
	end
	return entries
end

-- Command keys must not consume printable characters used by the fuzzy query.
local HIDDEN_KEY = "<C-h>"

local function show_path_picker(kind, start_path, callback, opts)
	assert(type(start_path) == "string", "picker start path must be a string")
	assert(type(callback) == "function", "picker callback must be a function")

	opts = opts or {}
	local show_hidden = opts.show_hidden == true
	local initial_query = opts.query
	local query = type(initial_query) == "string" and initial_query or ""
	local directory = start_path
	local ok, entries = pcall(path_entries, kind, directory, show_hidden)
	if not ok then
		ui.notify(tostring(entries), { level = "err" })
		return
	end

	local selected = 1
	local visible = matching_indices(entries, query)
	local first_visible = 1
	local max_rows = math.min(8, math.max(1, #entries))
	local query_text = ui.text({ text = "" })
	local row_nodes = {}
	local children = { query_text }
	for index = 1, max_rows do
		row_nodes[index] = ui.text({ text = "" })
		children[#children + 1] = row_nodes[index]
	end
	local footer = ui.text({ text = "" })
	children[#children + 1] = footer

	local picker_element
	local completed = false
	local function finish(path)
		if completed then
			return
		end
		completed = true
		if picker_element then
			picker_element.hide()
		end
		picker_element = nil
		callback(path)
	end

	local function update()
		visible, selected, first_visible = update_picker(
			entries,
			selected,
			first_visible,
			query,
			row_nodes,
			query_text,
			footer,
			"No matching entries",
			string.format("  %s: hidden %s", HIDDEN_KEY, show_hidden and "on" or "off")
		)
	end

	local function navigate(path)
		local loaded, next_entries = pcall(path_entries, kind, path, show_hidden)
		if not loaded then
			ui.notify(tostring(next_entries), { level = "err" })
			return
		end
		directory = path
		entries = next_entries
		query = ""
		selected = 1
		first_visible = 1
		update()
	end

	local function toggle_hidden()
		show_hidden = not show_hidden
		local loaded, next_entries = pcall(path_entries, kind, directory, show_hidden)
		if not loaded then
			show_hidden = not show_hidden
			ui.notify(tostring(next_entries), { level = "err" })
			return
		end
		entries = next_entries
		selected = 1
		first_visible = 1
		update()
	end

	update()
	picker_element = ui.create({
		type = "modal",
		title = kind == "dir" and "Choose Directory" or "Choose File",
		content = ui.column(children),
		on_key = function(_, key)
			if key.key == "<Esc>" then
				finish(nil)
			elseif key.key == "<CR>" then
				local item_index = visible[selected]
				local entry = item_index and entries[item_index]
				if entry and entry.select then
					finish(entry.path)
				elseif entry and entry.navigate then
					navigate(entry.path)
				end
			elseif key.key == HIDDEN_KEY then
				toggle_hidden()
			elseif key.key == "<Up>" then
				if #visible > 0 then
					selected = ((selected - 2) % #visible) + 1
				end
				update()
			elseif key.key == "<Down>" then
				if #visible > 0 then
					selected = (selected % #visible) + 1
				end
				update()
			elseif key.key == "<BS>" then
				query = text.remove_last_character(query)
				selected = 1
				update()
			elseif key.text then
				query = query .. key.text
				selected = 1
				update()
			end
		end,
		on_paste = function(_, text)
			query = query .. text
			selected = 1
			update()
		end,
	})
	picker_element.show()
end

function pick.file(start_path, callback, opts)
	show_path_picker("file", start_path, callback, opts)
end

function pick.dir(start_path, callback, opts)
	show_path_picker("dir", start_path, callback, opts)
end

return pick
