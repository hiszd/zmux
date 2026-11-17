local ui = cmd.ui
local style = cmd.style
local text = require("zmux.ui.text")

local input = {}

-- Opens a focus-taking modal that edits one line of text. Enter calls back with the
-- entered text, including an empty string; Escape calls back with nil. Additional
-- key bindings are passed through to the Modal and share its bottom legend.
function input.open(options, callback)
	assert(type(callback) == "function", "input callback must be a function")
	options = options or {}
	local value = options.value or ""
	assert(type(value) == "string", "input value must be a string")
	local placeholder = options.placeholder
	local prompt = options.prompt
	local additional_keys = options.keys or {}

	local prompt_text = ui.text({ text = "" })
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

	local keys = {
		{ key = "<CR>", action = function() finish(value) end, desc = "submit" },
		{ key = "<Esc>", action = function() finish(nil) end, desc = "cancel" },
		{
			key = "<BS>",
			action = function()
				value = text.remove_last_character(value)
				update()
			end,
			desc = "backspace",
		},
	}
	for _, binding in ipairs(additional_keys) do
		keys[#keys + 1] = binding
	end

	update()
	input_element = ui.create({
		type = "modal",
		title = options.title or "Input",
		content = prompt_text,
		keys = keys,
		on_key = function(_, key)
			if key.text then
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
