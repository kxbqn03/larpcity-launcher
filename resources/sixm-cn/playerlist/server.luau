--!strict
-- LarpCity 联机在线玩家列表、实时延迟监控、方位雷达与跨图一键传送服务端插件（按 END 键打开，/net 开关右上角延迟浮条）

local DIRS = { "正北", "东北", "正东", "东南", "正南", "西南", "正西", "西北" }

export type RosterEntry = {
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

local net_stats: { [number]: { ping: number, jitter: number, loss: number } } = {}

local function round1(v: number): number
	return math.floor(v * 10 + 0.5) / 10
end

local function build_roster(): { RosterEntry }
	local out: { RosterEntry } = {}
	for _, p in players() do
		local st = net_stats[p.id]
		local entry: RosterEntry = {
			id = p.id,
			name = p.name,
			zone = p.zone or 0,
		}
		if p.pos then
			entry.x = round1(p.pos.x)
			entry.y = round1(p.pos.y)
			entry.z = round1(p.pos.z)
		end
		if st then
			entry.ping = st.ping
			entry.jitter = st.jitter
			entry.loss = st.loss
		end
		table.insert(out, entry)
	end
	table.sort(out, function(a, b)
		return a.id < b.id
	end)
	return out
end

local function chat_sys(to: number, text: string)
	net.emit(to, "chat:add", { kind = "system", text = text })
end

local last_store_at = -10.0
local last_sig = ""

local function roster_sig(roster: { RosterEntry }): string
	local parts: { string } = {}
	for _, r in roster do
		table.insert(parts, string.format("%d:%s:%d:%d:%d", r.id, r.name, r.zone, r.ping or -1, r.loss or 0))
	end
	return table.concat(parts, "|")
end

local function broadcast_roster(force_store: boolean)
	local roster = build_roster()
	if #roster > 0 then
		net.emit(-1, "playerlist:sync", roster)
	end
	local sig = roster_sig(roster)
	local t = now()
	if force_store or (sig ~= last_sig and t - last_store_at >= 2.0) or (t - last_store_at >= 2.5) then
		store.set("online", roster)
		last_sig = sig
		last_store_at = t
	end
end

local function format_dir_dist(ax: number, ay: number, bx: number, by: number): string
	local dx = bx - ax
	local dy = by - ay
	local dist = math.sqrt(dx * dx + dy * dy)
	if dist < 15 then
		return string.format("就在身旁 %dm", math.floor(dist + 0.5))
	end
	local deg = (math.deg(math.atan2(dx, dy)) + 360) % 360
	local idx = (math.floor((deg + 22.5) / 45) % 8) + 1
	local dir = DIRS[idx]
	if dist >= 1000 then
		return string.format("%s %.1fkm", dir, dist / 1000)
	end
	return string.format("%s %dm", dir, math.floor(dist + 0.5))
end

local function find_player(who: string): (number?, string?)
	local id = tonumber((who:gsub("^#", "")))
	if id and player(id) then
		return id, nil
	end
	local low = who:lower()
	local exact: { number } = {}
	local starts: { number } = {}
	for _, p in players() do
		local pn = p.name:lower()
		if pn == low then
			table.insert(exact, p.id)
		elseif pn:sub(1, #low) == low then
			table.insert(starts, p.id)
		end
	end
	if #exact == 1 then
		return exact[1], nil
	elseif #exact == 0 and #starts == 1 then
		return starts[1], nil
	elseif #exact + #starts == 0 then
		return nil, "未找到玩家 `" .. who .. "`"
	end
	return nil, "`" .. who .. "` 匹配多位玩家，请使用 #ID"
end

local function do_goto(src: number, target_id: number)
	if src == 0 then
		return print("/goto 仅限游戏内玩家使用")
	end
	if src == target_id then
		return notice(src, "不能传送到自己当前位置")
	end
	local me = player(src)
	local target = player(target_id)
	if not me or not target then
		return notice(src, "目标玩家已离线")
	end
	local my_zone = me.zone or 0
	local target_zone = target.zone or 0
	if my_zone ~= target_zone then
		local msg = string.format(
			"无法传送：你在分线 %d，%s 在分线 %d（故事模式=分线1，自由漫游=分线0）",
			my_zone,
			target.name,
			target_zone
		)
		chat_sys(src, msg)
		return notice(src, msg)
	end
	if not target.pos then
		return notice(src, "目标坐标尚未同步，请等待 2 秒后重试")
	end
	net.emit(src, "playerlist:tp", {
		id = target.id,
		name = target.name,
		x = target.pos.x + 2.0,
		y = target.pos.y,
		z = target.pos.z + 0.5,
	})
	chat_sys(src, string.format("正在一键传送到 #%d %s 身边...", target.id, target.name))
	notice(target.id, string.format("%s (#%d) 正在传送到你身边", me.name, src))
end

net.on("playerlist:ping", function(src: number, seq: any, t0: any)
	net.emit(src, "playerlist:pong", seq, t0)
end)

net.on("playerlist:rtt", function(src: number, ping: any, jitter: any, loss: any)
	local p = math.clamp(math.floor((tonumber(ping) or 0) + 0.5), 0, 9999)
	local j = math.clamp(math.floor((tonumber(jitter) or 0) + 0.5), 0, 9999)
	local l = math.clamp(math.floor((tonumber(loss) or 0) + 0.5), 0, 100)
	net_stats[src] = { ping = p, jitter = j, loss = l }
end)

net.on("playerlist:req", function(src: number)
	net.emit(src, "playerlist:sync", build_roster())
end)

net.on("playerlist:goto", function(src: number, target_id: any)
	local id = tonumber(target_id)
	if id then
		do_goto(src, id)
	end
end)

local function handle_find(src: number)
	local roster = build_roster()
	if src == 0 then
		local parts: { string } = {}
		for _, r in roster do
			local ps = if r.ping ~= nil then string.format(" %dms", r.ping) else ""
			table.insert(parts, string.format("#%d %s(分线%d%s)", r.id, r.name, r.zone, ps))
		end
		return print("在线 " .. tostring(#parts) .. " 人: " .. table.concat(parts, ", "))
	end
	local me = player(src)
	if not me then
		return
	end
	chat_sys(src, string.format("当前房间在线 %d 人（按 END 键打开可视化列表与延迟监测）：", #roster))
	for _, r in roster do
		local ptag = if r.ping ~= nil then string.format(" [%dms]", r.ping) else ""
		if r.id == src then
			chat_sys(src, string.format("  #%d %s [我 · 分线%d]%s", r.id, r.name, r.zone, ptag))
		elseif r.zone ~= (me.zone or 0) then
			local ztag = if r.zone == 1 then "故事分线1" else ("分线" .. tostring(r.zone))
			chat_sys(src, string.format("  #%d %s [%s · 不可见]%s", r.id, r.name, ztag, ptag))
		elseif me.pos and r.x and r.y then
			local dd = format_dir_dist(me.pos.x, me.pos.y, r.x, r.y)
			chat_sys(src, string.format("  #%d %s · %s%s  (输入 /goto #%d 传送)", r.id, r.name, dd, ptag, r.id))
		else
			chat_sys(src, string.format("  #%d %s · 坐标同步中%s", r.id, r.name, ptag))
		end
	end
end

local function handle_goto(src: number, args: { string })
	if src == 0 then
		return print("/goto 仅限游戏内玩家使用")
	end
	local who = args[1]
	if not who or who == "" then
		return chat_sys(src, "用法: /goto <玩家名或#ID>（也可按 END 键直接选人回车传送）")
	end
	local tid, err = find_player(who)
	if not tid then
		return chat_sys(src, err or "未找到目标玩家")
	end
	do_goto(src, tid)
end

register_command("find", handle_find, { help = "查看好友实时距离、方位与延迟: /find" })
register_command("who", handle_find, { help = "同 /find（查看在线玩家方位与延迟）" })
register_command("goto", handle_goto, { help = "一键传送到好友身边: /goto <名字或#ID>" })
register_command("to", handle_goto, { help = "同 /goto（传送找好友）" })

set_interval(1500, function()
	if #players() > 0 then
		broadcast_roster(false)
	elseif last_sig ~= "" then
		store.set("online", {})
		last_sig = ""
	end
end)

on("player_joined", function(p)
	broadcast_roster(true)
	set_timeout(2500, function()
		if player(p.id) then
			notice(p.id, "提示：按 END 键弹出玩家列表与延迟，输入 /net 开关右上角常驻延迟浮条，/find 查方位")
		end
	end)
end)

on("player_left", function(p)
	net_stats[p.id] = nil
	broadcast_roster(true)
end)

on("resource_started", function()
	broadcast_roster(true)
end)

on("resource_stopping", function()
	store.set("online", {})
end)
