-- lua-switch by stein197; Copyright (c) 2021 Nail' Gafarov; MIT licensed.

local function default() end

local function switch(var)
  return function(map)
    for case, value in pairs(map) do
      local matches = false
      if type(case) == "table" then
        for _, candidate in pairs(case) do
          if candidate == var then
            matches = true
            break
          end
        end
      else
        matches = var == case
      end
      if matches then
        if type(value) == "function" then
          return value()
        end
        return value
      end
    end
    if map[default] then
      local default_value = map[default]
      if type(default_value) == "function" then
        return default_value()
      end
      return default_value
    end
  end
end

return function()
  return switch, default
end
