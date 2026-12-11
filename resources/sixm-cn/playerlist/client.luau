--!strict
-- LarpCity 联机实时网络延迟监测、在线玩家列表与传送雷达（右上角常驻延迟浮条 + END 键列表 + /net 开关）

local COLUMNS = 60
local MINI_COLS = 46
local PAGE = 10
local PROBE_INTERVAL = 2.0
local PROBE_TIMEOUT = 4.0
local PROBE_WINDOW = 15
local DIRS = { "正北", "东北", "正东", "东南", "正南", "西南", "正西", "西北" }

type Entry = {
	id: number,
	name: string,
	zone: number,
	x: number?,
	y: number?,
	z: number?,
	ping: number?,
	jitter: number?,
	loss: number?,
}

local roster: { Entry } = {}
local open = false
local selected = 1
local shown_hud = false
local last_draw = -1.0

-- 网络延迟 / 抖动 / 丢包探测状态
local mini_net = true
local probe_seq = 0
local last_probe_at = -10.0
local last_mini_draw = -1.0
local pending_probes: { [number]: number } = {}
local recent_results: { boolean } = {}
local cur_ping: number? = nil
local cur_jitter = 0
local cur_loss = 0
local min_ping: number? = nil
local max_ping: number? = nil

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

local function str_width(text: string): number
	local w = 0
	for _, code in utf8.codes(text) do
		w += char_width(code)
	end
	return w
end

local function fit_width(text: string, max_cols: number): string
	local used = 0
	local parts: { string } = {}
	for _, code in utf8.codes(text) do
		local cw = char_width(code)
		if used + cw > max_cols then
			break
		end
		used += cw
		table.insert(parts, utf8.char(code))
	end
	return table.concat(parts)
end

local function ping_tone(ms: number?, loss: number): string
	if (ms ~= nil and ms > 180) or loss > 5 then
		return "red"
	elseif (ms ~= nil and ms >= 80) or loss > 0 then
		return "warn"
	end
	return "good"
end

local function push_probe_result(ok: boolean)
	table.insert(recent_results, ok)
	while #recent_results > PROBE_WINDOW do
		table.remove(recent_results, 1)
	end
	local lost = 0
	for _, v in recent_results do
		if not v then
			lost += 1
		end
	end
	if #recent_results > 0 then
		cur_loss = math.floor((lost * 100) / #recent_results + 0.5)
	else
		cur_loss = 0
	end
end

local function net_summary_text(): string
	local p_txt = if cur_ping ~= nil then string.format("%dms", cur_ping) else "测速中..."
	return string.format("NET %s · 抖动 %dms · 丢包 %d%%", p_txt, cur_jitter, cur_loss)
end

local function format_rel(ax: number, ay: number, bx: number, by: number): (string, string)
	local dx = bx - ax
	local dy = by - ay
	local dist = math.sqrt(dx * dx + dy * dy)
	if dist < 15 then
		return string.format("身旁 %dm", math.floor(dist + 0.5)), "good"
	end
	local deg = (math.deg(math.atan2(dx, dy)) + 360) % 360
	local idx = (math.floor((deg + 22.5) / 45) % 8) + 1
	local dir = DIRS[idx]
	if dist >= 1000 then
		return string.format("%s %.1fkm", dir, dist / 1000), "value"
	end
	return string.format("%s %dm", dir, math.floor(dist + 0.5)), "value"
end

local function find_entry(id: number): Entry?
	for _, e in roster do
		if e.id == id then
			return e
		end
	end
	return nil
end

local function draw_mini_net()
	if open or not mini_net then
		return
	end
	local count = if #roster > 0 then #roster else #players()
	local left_txt = net_summary_text()
	local right_txt = string.format("%d人 [END]", count)
	local tone = ping_tone(cur_ping, cur_loss)
	local rcol = math.max(str_width(left_txt) + 2, MINI_COLS - str_width(right_txt) - 1)
	local rows: { any } = {
		{
			band = "plain",
			spans = {
				{ 0, left_txt, tone },
				{ rcol, right_txt, "dim" },
			},
		},
	}
	if ui.show("hud", MINI_COLS, rows) then
		shown_hud = true
	end
	last_mini_draw = now()
end

local function draw()
	if not open then
		return
	end
	local mine = me()
	local my_id = if mine then mine.id else -1
	local my_entry = if mine then find_entry(mine.id) else nil
	local my_zone = if my_entry then my_entry.zone else 0

	local my_info = if mine then player(mine.id) else nil
	local mx: number? = if my_info and my_info.pos then my_info.pos.x elseif my_entry then my_entry.x else nil
	local my: number? = if my_info and my_info.pos then my_info.pos.y elseif my_entry then my_entry.y else nil

	local total = #roster
	if total == 0 then
		selected = 1
	else
		selected = math.clamp(selected, 1, total)
	end

	local title_left = string.format("在线玩家 (%d人) · END键", total)
	local title_right = "↑↓选人 Enter传送 Esc关"
	local right_col = math.max(str_width(title_left) + 2, COLUMNS - str_width(title_right) - 1)
	local p_txt = if cur_ping ~= nil then string.format("%dms", cur_ping) else "测速中..."
	local mini_hint = if mini_net then "[H隐藏浮条]" else "[H显示浮条]"
	local net_line = string.format("本机延迟: %s · 抖动 %dms · 丢包 %d%%", p_txt, cur_jitter, cur_loss)
	local net_rcol = math.max(str_width(net_line) + 2, COLUMNS - str_width(mini_hint) - 1)

	local rows: { any } = {
		{
			band = "title",
			spans = {
				{ 0, title_left, "heading" },
				{ right_col, title_right, "dim" },
			},
		},
		{
			band = "head",
			spans = {
				{ 0, net_line, ping_tone(cur_ping, cur_loss) },
				{ net_rcol, mini_hint, "dim" },
			},
		},
	}

	if total == 0 then
		table.insert(rows, {
			band = "plain",
			spans = { { 1, "正在同步在线玩家列表，请稍候...", "dim" } },
		})
	else
		local first = math.floor((selected - 1) / PAGE) * PAGE + 1
		local last = math.min(first + PAGE - 1, total)
		for i = first, last do
			local e = roster[i]
			local is_me = (e.id == my_id)
			local is_sel = (i == selected)
			local prefix = if is_sel then "> " else "  "
			local left = string.format("%s#%d %s", prefix, e.id, e.name)

			local right_text = ""
			local right_tone = "dim"
			local p_ms = if is_me then cur_ping else e.ping
			local p_suffix = if p_ms ~= nil then string.format(" · %dms", p_ms) else ""

			if is_me then
				local ztext = if e.zone == 1 then "故事分线1" elseif e.zone == 0 then "主位面" else ("分线" .. tostring(e.zone))
				right_text = "(我) [" .. ztext .. "]" .. p_suffix
				right_tone = "accent"
			elseif e.zone ~= my_zone then
				local ztext = if e.zone == 1 then "故事分线1" elseif e.zone == 0 then "主位面" else ("分线" .. tostring(e.zone))
				right_text = "[" .. ztext .. " · 不可见]" .. p_suffix
				right_tone = "warn"
			else
				local local_p = player(e.id)
				local tx: number? = if local_p and local_p.pos then local_p.pos.x else e.x
				local ty: number? = if local_p and local_p.pos then local_p.pos.y else e.y
				if mx and my and tx and ty then
					local rel, rel_tone = format_rel(mx, my, tx, ty)
					right_text = rel .. p_suffix
					if p_ms ~= nil and (p_ms > 180 or (e.loss or 0) > 5) then
						right_tone = "red"
					else
						right_tone = rel_tone
					end
				else
					right_text = "坐标同步中" .. p_suffix
					right_tone = "dim"
				end
			end

			local rw = str_width(right_text)
			local rcol = math.max(18, COLUMNS - rw - 1)
			local clipped_left = fit_width(left, math.max(10, rcol - 2))
			table.insert(rows, {
				band = if is_sel then "selected" else "plain",
				spans = {
					{ 0, clipped_left, if is_me then "accent" elseif is_sel then "heading" else "text" },
					{ rcol, right_text, right_tone },
				},
			})
		end
	end

	table.insert(rows, { band = "rule", spans = {} })
	local page_txt = if total > 0 then string.format("%d/%d ", selected, total) else ""
	table.insert(rows, {
		band = "plain",
		spans = { { 0, page_txt .. "R刷新 · /net延迟浮条 · /find查方位 · /goto #ID", "dim" } },
	})

	if ui.show("hud", COLUMNS, rows) then
		shown_hud = true
	end
	last_draw = now()
end

local function set_open(on: boolean)
	open = on
	input.capture(on)
	if on then
		net.emit("playerlist:req")
		draw()
	elseif mini_net then
		draw_mini_net()
	elseif shown_hud then
		ui.hide("hud")
		shown_hud = false
	end
end

net.on("playerlist:pong", function(seq: any, t0: any)
	local s = tonumber(seq)
	if s == nil or pending_probes[s] == nil then
		return
	end
	pending_probes[s] = nil
	local start_t = tonumber(t0) or now()
	local rtt = math.max(1, math.floor((now() - start_t) * 1000 + 0.5))
	if cur_ping ~= nil then
		cur_jitter = math.floor(cur_jitter * 0.7 + math.abs(rtt - cur_ping) * 0.3 + 0.5)
	else
		cur_jitter = 0
	end
	cur_ping = rtt
	if min_ping == nil or rtt < min_ping then
		min_ping = rtt
	end
	if max_ping == nil or rtt > max_ping then
		max_ping = rtt
	end
	push_probe_result(true)
	net.emit("playerlist:rtt", rtt, cur_jitter, cur_loss)
	if open then
		draw()
	elseif mini_net then
		draw_mini_net()
	end
end)

net.on("playerlist:sync", function(list: any)
	if type(list) ~= "table" then
		return
	end
	local parsed: { Entry } = {}
	for _, item in list do
		if type(item) == "table" and item.id ~= nil then
			table.insert(parsed, {
				id = tonumber(item.id) or 0,
				name = tostring(item.name or "?"),
				zone = tonumber(item.zone) or 0,
				x = tonumber(item.x),
				y = tonumber(item.y),
				z = tonumber(item.z),
				ping = tonumber(item.ping),
				jitter = tonumber(item.jitter),
				loss = tonumber(item.loss),
			})
		end
	end
	roster = parsed
	if #roster > 0 then
		selected = math.clamp(selected, 1, #roster)
	else
		selected = 1
	end
	if open then
		draw()
	elseif mini_net then
		draw_mini_net()
	end
end)

net.on("playerlist:tp", function(d: any)
	if type(d) ~= "table" or d.x == nil or d.y == nil or d.z == nil then
		return
	end
	if teleport.busy() then
		ui.notify("当前正在传送中，请稍候完成...", 2500)
		return
	end
	teleport.to(tonumber(d.x) or 0, tonumber(d.y) or 0, tonumber(d.z) or 0)
	ui.notify(string.format("正在传送到 #%s %s 身边...", tostring(d.id or "?"), tostring(d.name or "")), 3500)
end)

register_command("plist", function()
	set_open(not open)
end, { help = "开关在线玩家列表与传送雷达 (同 END 键)" })

register_command("net", function()
	mini_net = not mini_net
	if not open then
		if mini_net then
			draw_mini_net()
		elseif shown_hud then
			ui.hide("hud")
			shown_hud = false
		end
	else
		draw()
	end
	local p_txt = if cur_ping ~= nil then string.format("%dms (最低%dms/最高%dms)", cur_ping, min_ping or cur_ping, max_ping or cur_ping) else "测速中"
	ui.notify(
		string.format(
			"网络监控浮条已%s · 当前 %s · 抖动 %dms · 丢包 %d%%",
			if mini_net then "开启" else "隐藏",
			p_txt,
			cur_jitter,
			cur_loss
		),
		4000
	)
end, { help = "开关右上角实时延迟/丢包浮条并查看网络详情: /net" })

on("tick", function()
	local t = now()
	-- 定时探测端到端 SixM 网络延迟与丢包
	if t - last_probe_at >= PROBE_INTERVAL then
		last_probe_at = t
		probe_seq += 1
		pending_probes[probe_seq] = t
		net.emit("playerlist:ping", probe_seq, t)
	end
	for seq, sent_t in pending_probes do
		if t - sent_t >= PROBE_TIMEOUT then
			pending_probes[seq] = nil
			push_probe_result(false)
			net.emit("playerlist:rtt", cur_ping or 999, cur_jitter, cur_loss)
		end
	end

	if input.pressed("end") then
		set_open(not open)
		return
	end
	if not open then
		if mini_net and t - last_mini_draw >= 1.0 then
			draw_mini_net()
		end
		return
	end
	if input.pressed("escape") then
		return set_open(false)
	end
	if input.pressed("h") then
		mini_net = not mini_net
		ui.notify(if mini_net then "已开启右上角常驻延迟浮条" else "已隐藏右上角延迟浮条", 2000)
		draw()
		return
	end
	if input.pressed("r") then
		net.emit("playerlist:req")
		ui.notify("正在刷新在线玩家列表与延迟...", 1500)
		return
	end
	local n = #roster
	if n > 0 then
		if input.pressed("up") then
			selected = (selected - 2) % n + 1
			draw()
		elseif input.pressed("down") then
			selected = selected % n + 1
			draw()
		elseif input.pressed("pageup") then
			selected = math.max(1, selected - PAGE)
			draw()
		elseif input.pressed("pagedown") then
			selected = math.min(n, selected + PAGE)
			draw()
		elseif input.pressed("enter") then
			local target = roster[selected]
			local mine = me()
			if target and mine and target.id == mine.id then
				ui.notify("这是你自己，请用 ↑↓ 选择其他玩家后再按 Enter 传送", 2500)
			elseif target then
				net.emit("playerlist:goto", target.id)
				set_open(false)
			end
		end
	end
	if t - last_draw >= 0.5 then
		draw()
	end
end)

on("resource_stopping", function()
	if open then
		open = false
		input.capture(false)
	end
	if shown_hud then
		ui.hide("hud")
		shown_hud = false
	end
end)
