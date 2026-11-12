-- Helper to check if a table is strictly a sequential array (1..n)
local function isArray(t)
	if type(t) ~= "table" then
		return false
	end
	local count = 0
	for k in pairs(t) do
		if type(k) ~= "number" or k <= 0 or math.floor(k) ~= k then
			return false
		end
		count = count + 1
	end
	return count == #t
end

-- Helper to deep-copy standalone sub-tables so originals are never mutated
local function deepCopy(val)
	if type(val) ~= "table" then
		return val
	end
	local copy = {}
	for k, v in pairs(val) do
		copy[deepCopy(k)] = deepCopy(v)
	end
	return copy
end

-- Merges any number of arrays, dictionaries, or nested tables
local function merge(...)
	local result = {}
	local count = select("#", ...)

	for i = 1, count do
		local tbl = select(i, ...)
		if type(tbl) == "table" then
			if isArray(result) and isArray(tbl) then
				-- Append array elements sequentially
				local len = #result
				for j = 1, #tbl do
					result[len + j] = deepCopy(tbl[j])
				end
			else
				-- Merge key-value pairs and recurse on nested tables
				for k, v in pairs(tbl) do
					if type(v) == "table" and type(result[k]) == "table" then
						result[k] = merge(result[k], v)
					else
						result[k] = deepCopy(v)
					end
				end
			end
		end
	end

	return result
end

return { merge = merge }
