#!/usr/bin/env python3
"""
Apply safe, idempotent Simplified Chinese UI string-literal localizations to a traidy2222/sixm checkout.
Only replaces exact string literals so upstream Rust refactors never break compilation.
"""
from __future__ import annotations

import pathlib
import sys


REPLACEMENTS: dict[str, list[tuple[str, str]]] = {
    "mods/sixm/src/menu.rs": [
        ('format!("{} players in now"', 'format!("{} 人在线"'),
        ('"Servers"', '"SixM 联机房间列表"'),
        ('"server list open"', '"服务器列表已打开"'),
        ('"server list closed"', '"服务器列表已关闭"'),
        ('"refreshing..."', '"正在刷新房间列表..."'),
        ('"nothing on the list yet"', '"暂未获取到在线房间，可按 V 粘贴房号直连"'),
        ('"Enter join  R refresh  C copy  V paste  Esc close"', '"Enter加入  R刷新  C复制  V粘贴直连  Esc关闭"'),
        ('"Enter/A join  X refresh  B/Esc close"', '"Enter/A加入  X刷新  B/Esc关闭"'),
        ('"copied join command to clipboard"', '"已复制房间指令，可发给好友或粘贴直连"'),
        ('"clipboard has no valid join command"', '"剪贴板中未检测到有效的房间 IP 或 join 指令"'),
    ],
    "mods/sixm/src/console.rs": [
        ('"sixm console"', '"sixm 联机控制台"'),
        ('"type help  Enter run  Esc close"', '"help查看帮助  Enter执行  Ctrl+V粘贴  Esc关闭"'),
    ],
    "mods/sixm/src/tp.rs": [
        ('"tp <player name or #id>"', '"用法: tp <玩家名或#ID>"'),
        ('"not connected"', '"尚未连接任何联机房间"'),
        ('"no position from them yet"', '"对方坐标尚未同步，请稍等 2 秒后重试"'),
        ('"still teleporting"', '"正在传送中，请等待本次传送落地"'),
        ('format!("teleporting to {} (#{})", player.name, player.id)', 'format!("正在传送到 {} (#{}) 身边...", player.name, player.id)'),
        ('"the teleport failed"', '"传送失败，请稍后重试"'),
    ],
    "mods/sixm/src/ride.rs": [
        ('"you are in a car already"', '"你当前已经在载具内"'),
        ('"no other player\'s car beside you"', '"身边没有其他玩家的车辆可搭车"'),
        ('"no free seat"', '"该车辆已无空余座位"'),
        ('"riding along"', '"已搭车上座"'),
    ],
    "mods/sixm/src/lib.rs": [
        ('"players"', '"在线玩家"'),
    ],
}


def main() -> int:
    if len(sys.argv) < 2:
        print("Usage: localize_sixm.py <sixm_repo_dir>", file=sys.stderr)
        return 1

    root = pathlib.Path(sys.argv[1]).resolve()
    total_hits = 0
    for rel, pairs in REPLACEMENTS.items():
        path = root / rel
        if not path.is_file():
            print(f"[skip] missing {rel}")
            continue
        text = path.read_text(encoding="utf-8", errors="ignore")
        file_hits = 0
        for old, new in pairs:
            if old in text:
                text = text.replace(old, new)
                file_hits += 1
        if file_hits > 0:
            path.write_text(text, encoding="utf-8")
            total_hits += file_hits
        print(f"[ok] {rel}: {file_hits} replacements applied")

    print(f"Total replacements applied: {total_hits}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
