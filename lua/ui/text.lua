local text = {}

function text.remove_last_character(value)
	if #value == 0 then
		return value
	end
	local index = #value
	while index > 1 do
		local byte = value:byte(index)
		if byte < 128 or byte >= 192 then
			break
		end
		index = index - 1
	end
	return value:sub(1, index - 1)
end

return text
