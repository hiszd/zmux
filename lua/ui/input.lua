local ui = cmd.ui
local style = cmd.style
local text = require("zmux.ui.text")

local input = {}

-- Opens a focus-taking modal that edits one line of text. Enter calls back with the
-- entered text, including an empty string; Escape calls back with nil.
function input.open(options, callback)
	assert(type(callback) == "function", "input callback must be a function")
	options = options or {}
	local value = options.value or ""
	assert(type(value) == "string", "input value must be a string")
	local placeholder = options.placeholder
	local prompt = options.prompt

	local prompt_text = ui.text({ text = "" })
	local footer = ui.text({ text = "Enter: submit  Esc: cancel" })
	local input_element
	local completed = false

	local function finish(result)
		if completed then
			return
		end
		completed = true
		if input_element then
			input_element.hide()
		end
		input_element = nil
		callback(result)
	end

	local function update()
		local field
		if value == "" and placeholder then
			field = "(" .. placeholder .. ")▏"
		else
			field = value .. "▏"
		end
		local label = prompt and (prompt .. " ") or ""
		prompt_text.set("text", label .. field)
		prompt_text.set("style", style.ref("Modal.Input"))
	end

	update()
	input_element = ui.create({
		type = "modal",
		title = options.title or "Input",
		content = ui.column({ prompt_text, footer }),
		on_key = function(_, key)
			if key.key == "<Esc>" then
				finish(nil)
			elseif key.key == "<CR>" then
				finish(value)
			elseif key.key == "<BS>" then
				value = text.remove_last_character(value)
				update()
			elseif key.text then
				value = value .. key.text
				update()
			end
		end,
		on_paste = function(_, pasted)
			value = value .. pasted
			update()
		end,
	})
	input_element.show()
end

return input
