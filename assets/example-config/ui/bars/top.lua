local row = cmd.ui.row
local align = cmd.ui.align
local text = cmd.ui.text
local slices = cmd.ui.slices
local create = cmd.ui.create
local style = cmd.style

---@class ZmuxTabNode: ZmuxTextHandle
---@field tab_id string
---@type ZmuxTabNode[]
local tab_items = {}

---@param tab ZmuxTab
local function tab_text(tab)
	local p = tab.previous and "P" or ""
	local label = tab.name or tab.process or ""
	local title = string.format(" %d%s:%s ", tab.index, p, label)
	return title
end

local function find_tab_node(tab_id)
	for _, node in ipairs(tab_items) do
		if node.tab_id == tab_id then
			return node
		end
	end
end

local function find_tab(tab_id)
	for _, tab in ipairs(global.tabs) do
		if tab.id == tab_id then
			return tab
		end
	end
end

local function create_tab_node(tab)
	local node = text({
		text = tab_text(tab),
		style = style.ref(tab.selected and "Bar.TabActive" or "Bar.Tab"),
		events = {
			{
				{ "TabClosed" },
				function(self, _)
					self.destroy()
					for index, tabtab in ipairs(tab_items) do
						if tabtab.tab_id == tab.id then
							table.remove(tab_items, index)
							break
						end
					end
				end,
				{ tab = tab.id },
			},
			{
				{ "TabRenamed" },
				function(self, _)
					local t = find_tab(tab.id)
					self.set("text", tab_text(t))
				end,
				{ tab = tab.id },
			},
			{
				{ "TabSelected" },
				function(self, event)
					local t = global.tabs[tab.index]
					self.set("text", tab_text(t))
					if event.tab_id == tab.id then
						self.set("style", style.ref("Bar.TabActive"))
					else
						self.set("style", style.ref("Bar.Tab"))
					end
				end,
			},
		},
	})
	---@cast node ZmuxTabNode
	node.tab_id = tab.id
	return node
end

-- Tabs are keyed by stored index, so walk them in ascending index order.
---@param tabs_by_index table<integer, ZmuxTab>
---@return ZmuxTab[]
local function ordered_tabs(tabs_by_index)
	local indices = {}
	for tab in pairs(tabs_by_index) do
		table.insert(indices, tab)
	end
	table.sort(indices)
	local ordered = {}
	for _, tab in ipairs(indices) do
		table.insert(ordered, tabs_by_index[tab])
	end
	return ordered
end

---@param tab_id integer
---@return integer|nil
local function index_of_tab(tab_id)
	for _, tab in pairs(global.tabs or {}) do
		if tab.id == tab_id then
			return tab.index
		end
	end
end

local function rebuild_tabs(self, _)
	tab_items = {}
	for _, tab in ipairs(ordered_tabs(global.tabs or {})) do
		table.insert(tab_items, create_tab_node(tab))
	end
	self.set("children", tab_items)
end

local function add_tab(self, event)
	for _, tab in pairs(global.tabs or {}) do
		if tab.id == event.tab_id and not find_tab_node(tab.id) then
			local node = create_tab_node(tab)
			-- Place the new node after every existing node with a lower stored index.
			local position = 1
			for _, existing in ipairs(tab_items) do
				local existing_index = index_of_tab(existing.tab_id)
				if existing_index and existing_index < tab.index then
					position = position + 1
				end
			end
			table.insert(tab_items, position, node)
			self.set("children", tab_items)
			return
		end
	end
end

local tabs = row({}, {
	events = {
		{ { "ConfigLoaded", "SessionChanged", "WorkspaceChanged" }, rebuild_tabs },
		{ "TabCreated", add_tab },
	},
})

local leader = align({
	content = text({
		text = "",
		events = {
			{
				"LeaderModeChanged",
				function(self, event)
					self.set("text", event.active and "LEADER" or "")
				end,
			},
		},
	}),
	horizontal = "right",
	style = style.ref("Bar.Leader"),
	events = {
		{
			"LeaderModeChanged",
			function(self, event)
				self.set("style", style.ref(event.active and "Bar.LeaderActive" or "Bar.Leader"))
			end,
		},
	},
})

-- Divide the top Bar into three equal regions: tabs use the first two, and
-- the leader indicator occupies the rightmost one and aligns to its right edge.
local top_content = slices({
	slices = 4,
	items = {
		{ index = 1, width = 3, content = tabs },
		{ index = 4, width = 1, content = leader, style = style.ref("Bar.Leader") },
	},
})

--- Top Bar: tabs, leader indicator
local top_bar = create({
	type = "bar",
	position = "top",
	content = top_content,
	style = style.ref("Bar"),
	visible = true,
})

return { bar = top_bar }
