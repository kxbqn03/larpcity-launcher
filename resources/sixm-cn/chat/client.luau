--!strict
-- 游戏内联机聊天框（支持中文排版、Ctrl+V 粘贴中文与房号）：
-- T 打开聊天（/ 直接打开命令输入），Enter 发送并关闭，Esc 取消，上下键回溯历史，PgUp/PgDn 翻页。

local COLUMNS = 68
local KEEP = 200
local ROWS_OPEN, ROWS_CLOSED = 12, 6
local FADE = 12
local MAX_INPUT = 200
local RECALL = 50

type Piece = { text: string, color: any }
type Line = { at: number, pieces: { Piece } }

local lines: { Line } = {}
local open = false
local typing = ""
local sent: { string } = {}
local recall: number? = nil
local draft = ""
local scroll = 0
local suggestions: { { name: string, help: string } } = {}
local shown = false

local function char_width(code: number): number
	if code < 32 then
		return 0
	end
	if
		(code >= 0x1100 and code <= 0x115F)
		or (code >= 0x2E80 and code <= 0x303E)
		or (code >= 0x3041 and code <= 0x33FF)
		or (code >= 0x3400 and code <= 0x4DBF)
		or (code >= 0x4E00 and code <= 0x9FFF)
		or (code >= 0xAC00 and code <= 0xD7A3)
		or (code >= 0xF900 and code <= 0xFAFF)
		or (code >= 0xFE10 and code <= 0xFE19)
		or (code >= 0xFE30 and code <= 0xFE6F)
		or (code >= 0xFF01 and code <= 0xFF60)
		or (code >= 0xFFE0 and code <= 0xFFE6)
		or (code >= 0x20000 and code <= 0x2FFFD)
	then
		return 2
	end
	return 1
end

local function push(pieces: { Piece })
	table.insert(lines, { at = now(), pieces = pieces })
	while #lines > KEEP do
		table.remove(lines, 1)
	end
end

local function system(text: string, color: any?)
	push({ { text = text, color = color or "dim" } })
end

net.on("chat:add", function(m)
	if type(m) ~= "table" or type(m.text) ~= "string" then
		return
	end
	local who = tostring(m.author or "?")
	local c = m.color or "accent"
	local kind = m.kind
	if kind == "say" then
		push({ { text = who .. ": ", color = c }, { text = m.text, color = "text" } })
	elseif kind == "near" then
		push({ { text = "[附近] ", color = "dim" }, { text = who .. ": ", color = c }, { text = m.text, color = "text" } })
	elseif kind == "me" then
		push({ { text = "* " .. who .. " " .. m.text, color = c } })
	elseif kind == "whisper" then
		local mine = me()
		if mine and m.author_id == mine.id then
			push({ { text = "[悄悄话发给 " .. tostring(m.to_name or "?") .. "] " .. m.text, color = "accent" } })
		else
			push({ { text = "[悄悄话来自 " .. who .. "] " .. m.text, color = "accent" } })
		end
	elseif kind == "server" then
		push({ { text = "[系统公告] " .. m.text, color = "warn" } })
	else
		system(m.text)
	end
end)

net.on("chat:suggestions", function(list)
	if type(list) == "table" then
		suggestions = list
	end
end)

on("server_notice", function(text)
	system("[服务器提示] " .. tostring(text), "warn")
end)

register_command("clear", function()
	lines = {}
end, { help = "清空聊天窗口" })

register_command("help", function()
	system("快捷键: T 打开聊天 | Enter 发送 | Ctrl+V 粘贴 | Esc 关闭 | 上下键查历史 | PgUp/PgDn 翻页")
	system("/clear | /help")
	for _, s in suggestions do
		system("/" .. s.name .. (s.help ~= "" and ("  " .. s.help) or ""))
	end
end, { help = "查看聊天快捷键与指令列表" })

local function rows(pieces: { Piece }, width: number): { { any } }
	local cells = {}
	for _, p in pieces do
		for _, code in utf8.codes(p.text) do
			table.insert(cells, { ch = utf8.char(code), color = p.color, w = char_width(code) })
		end
	end
	local out = {}
	local at, first = 1, true
	while at <= #cells or first do
		local indent = if first then 0 else 2
		local room = math.max(2, width - indent)
		local stop = at - 1
		local used = 0
		local last_space = nil
		for i = at, #cells do
			local cw = cells[i].w
			if used + cw > room then
				break
			end
			if cells[i].ch == " " and used > math.floor(room / 3) then
				last_space = i
			end
			used += cw
			stop = i
		end
		if stop < #cells and last_space and last_space >= at then
			stop = last_space
		end
		if stop < at and at <= #cells then
			stop = at
		end
		local spans = {}
		local last = nil
		local col = indent
		for i = at, stop do
			local c = cells[i]
			if last and last[3] == c.color then
				last[2] ..= c.ch
			else
				last = { col, c.ch, c.color }
				table.insert(spans, last)
			end
			col += c.w
		end
		table.insert(out, spans)
		at = stop + 1
		while at <= #cells and cells[at].ch == " " do
			at += 1
		end
		first = false
	end
	return out
end

local function open_box(with: string)
	open = true
	typing = with
	recall = nil
	scroll = 0
	input.capture(true)
	input.text(true)
	local _ = input.typed()
end

local function close_box()
	open = false
	typing = ""
	recall = nil
	scroll = 0
	input.text(false)
	input.capture(false)
end

local function drop_last(s: string): string
	if s == "" then
		return s
	end
	local last = utf8.offset(s, -1)
	return if last then s:sub(1, last - 1) else ""
end

local function send(line: string)
	line = line:match("^%s*(.-)%s*$") or ""
	if line == "" then
		return
	end
	if sent[#sent] ~= line then
		table.insert(sent, line)
		if #sent > RECALL then
			table.remove(sent, 1)
		end
	end
	if line:sub(1, 1) == "/" then
		execute(line:sub(2))
	else
		net.emit("chat:message", line)
	end
end

local function keys()
	if not open then
		if input.pressed("t") then
			open_box("")
		elseif input.pressed("slash") then
			open_box("/")
		end
		return
	end
	local done, line = false, nil
	for _, code in utf8.codes(input.typed()) do
		if code == 13 then
			done, line = true, typing
			break
		elseif code == 27 then
			done = true
			break
		elseif code == 8 then
			typing = drop_last(typing)
		elseif code >= 32 and (utf8.len(typing) or 0) < MAX_INPUT then
			typing ..= utf8.char(code)
		end
	end
	if not done and input.pressed("escape") then
		done = true
	elseif not done and input.pressed("enter") then
		done, line = true, typing
	end
	if input.pressed("up") and #sent > 0 then
		if recall == nil then
			draft = typing
			recall = #sent
		else
			recall = math.max(1, recall - 1)
		end
		typing = sent[recall]
	end
	if input.pressed("down") and recall ~= nil then
		if recall < #sent then
			recall += 1
			typing = sent[recall]
		else
			recall = nil
			typing = draft
		end
	end
	if input.pressed("pageup") then
		scroll += 5
	end
	if input.pressed("pagedown") then
		scroll = math.max(0, scroll - 5)
	end
	if done then
		close_box()
		if line then
			send(line)
		end
	end
end

local function tail_for_width(text: string, max_cols: number): string
	local codes = {}
	for _, code in utf8.codes(text) do
		table.insert(codes, { ch = utf8.char(code), w = char_width(code) })
	end
	local used = 0
	local start = #codes + 1
	for i = #codes, 1, -1 do
		if used + codes[i].w > max_cols then
			break
		end
		used += codes[i].w
		start = i
	end
	local parts = {}
	for i = start, #codes do
		table.insert(parts, codes[i].ch)
	end
	return table.concat(parts)
end

local function draw()
	local t = now()
	local all = {}
	for _, l in lines do
		if open or t - l.at < FADE then
			for _, r in rows(l.pieces, COLUMNS) do
				table.insert(all, r)
			end
		end
	end
	if not open and #all == 0 then
		if shown then
			ui.hide("left")
			shown = false
		end
		return
	end
	local count = if open then ROWS_OPEN else ROWS_CLOSED
	scroll = math.min(scroll, math.max(0, #all - count))
	local last = #all - scroll
	local first = math.max(1, last - count + 1)
	local out = {}
	if open then
		local back = if scroll > 0 then ("  (上翻 " .. scroll .. " 行)") else ""
		table.insert(out, { band = "title", spans = { { 0, "联机聊天" .. back, "heading" }, { COLUMNS - 24, "/help帮助 Ctrl+V粘贴 Esc关", "dim" } } })
	end
	for i = first, last do
		table.insert(out, { band = "plain", spans = all[i] })
	end
	if open then
		local room = COLUMNS - 4
		local shownText = tail_for_width(typing, room)
		local cursor = if math.floor(t * 2) % 2 == 0 then "_" else " "
		table.insert(out, { band = "selected", spans = { { 0, "> ", "accent" }, { 2, shownText .. cursor, "heading" } } })
		local word = typing:match("^/(%S*)$")
		if word then
			local n = 0
			for _, s in suggestions do
				if n < 4 and s.name:sub(1, #word) == word:lower() then
					table.insert(out, { band = "plain", spans = { { 2, "/" .. s.name, "value" }, { 4 + #s.name, s.help, "dim" } } })
					n += 1
				end
			end
		end
	end
	ui.show("left", COLUMNS, out)
	shown = true
end

on("tick", function()
	keys()
	draw()
end)

on("resource_stopping", function()
	if open then
		close_box()
	end
	ui.hide("left")
end)
