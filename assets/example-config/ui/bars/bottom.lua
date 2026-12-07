local ui = cmd.ui
local style = cmd.style

-- The bottom Bar uses the same two-thirds/one-third split for status and
-- session/terminal information.

local bottom_content = ui.slices({
	slices = 3,
	items = {
		-- status text
		{
			index = 2,
			width = 2,
			content = ui.align({
				content = ui.text({
					text = "",
					events = {
						{
							{
								"ConfigLoaded",
								"ClientLoaded",
								"LastErrorChanged",
								"SessionCreated",
								"SessionChanged",
								"SessionClosed",
								"WorkspaceChanged",
								"TabCreated",
								"TabClosed",
								"TabSelected",
								"TerminalInfoChanged",
								"ProcessExited",
							},
							function(self, _)
								if global.last_error then
									self.set("text", string.format(" Error: %s ", global.last_error))
								elseif not global.active_tab then
									self.set("text", " No active tab ")
								else
									local status = global.active_tab.running and "running" or "exited"
									local name = global.active_tab.process or global.active_tab.process
									self.set("text", string.format(" %s · %s ", name, status))
								end
							end,
						},
					},
				}),
				horizontal = "right",
			}),
		},
		-- session text
		{
			index = 1,
			width = 1,
			content = ui.align({
				content = ui.text({
					text = "",
					events = {
						{
							{
								"SessionChanged",
								"SessionRenamed",
								"ConfigLoaded",
								"WorkspaceChanged",
								"WorkspaceRenamed",
							},
							function(self, _)
								local ws = global.active_workspace and global.active_workspace.name or ""
								local ses = global.session and global.session.name or ""
								local txt = string.format("%s:%s", ses, ws)
								self.set("text", txt)
							end,
						},
					},
				}),
				horizontal = "left",
			}),
		},
	},
})

local bottom_bar = cmd.ui.create({
	type = "bar",
	position = "bottom",
	content = bottom_content,
	style = style.ref("Bar"),
	visible = true,
	events = {
		{
			{ "ClientLoaded", "ConfigLoaded", "LastErrorChanged" },
			function(self, _)
				self.set("style", style.ref(global.last_error and "Bar.Error" or "Bar"))
			end,
		},
	},
})

return { bar = bottom_bar }
