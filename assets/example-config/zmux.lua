-- User configuration for zmux.
-- `opt.config_version` must be the first executable statement.
-- LuaLS definitions and library sources are installed by `zmux config init`.
opt.config_version = 1

-- Uncomment to customize the prefix key, sequence timeout, or default shell.
-- opt.prefix_key = "<C-Space>"
-- opt.sequence_timeout_ms = 700
-- Set true to watch this file and reload client configuration after edits.
-- opt.live_reload = true
-- The built-in config uses /usr/bin/fish; uncomment to choose another shell.
-- opt.default_shell = "/bin/bash"

require("opts")
require("ui")
require("keybinds")

local style = cmd.style

-- A custom group can derive each attribute from the matching property of a
-- built-in group. These references stay live when Bar.TabActive changes.
-- style.create("Example.TabActive", {
--     fg = style.ref("Bar.TabActive"),
--     bg = style.ref("Bar.TabActive"),
--     bold = style.ref("Bar.TabActive"),
-- })

-- Defining a theme registers it; it does not activate the theme. Calling
-- define_theme again with the same name merges only the fields supplied.
-- The first table defines colors and roles; the second defines style groups.
-- Groups not listed here retain their current definitions when it is applied.
-- style.define_theme("ocean", {
--     primary = "#6dd6c7",
--     muted = "#8fb3cf",
--     surface = "#10283f", -- a user-defined color name
-- }, {
--     Bar = { fg = "#d8e6f3", bg = "surface" },
--     ["Bar.Tab"] = { fg = "muted" },
--     ["Bar.TabActive"] = { fg = "surface", bg = "primary", bold = true },
--     ["Bar.Leader"] = { fg = "#d8e6f3", bg = "#23577a" },
--     ["Bar.Status"] = { fg = "#d8e6f3", bg = "surface" },
--     ["Bar.Error"] = { fg = "#ff8f8f", bg = "surface" },
-- })

-- PreAttach hooks run after the TUI is initialized and before the Client attaches.
-- `args` contains raw command-line arguments (excluding the executable), and
-- `launch` holds the resolved launch settings. Awaited handlers pause attachment
-- until their interactive work completes.
--
-- Example: use the Session picker for `zmux list -a`.
-- cmd.event.on("PreAttach", function()
--     if args[1] == "list" then
--         cmd.session.ui.pick()
--     end
-- end, { await = true })
--
-- ClientLoaded runs after queued startup commands have settled and before the
-- first normal frame. Commands here are applied before that frame is drawn.
-- cmd.event.on("ClientLoaded", function()
--     if launch.command == "new" then
--         cmd.tab.create()
--     end
-- end)

-- The picker includes the built-in "default" theme and themes defined above.
cmd.key.bind("th", function()
    cmd.ui.pick.item(cmd.style.themes(), function(theme)
        if theme then cmd.style.apply_theme(theme) end
    end)
end, { desc = "Choose a style theme" })
