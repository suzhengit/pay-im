#!/usr/bin/env bash
# 检查仓库内所有 .md 的相对链接、图片路径和锚点(#标题)。
#   - 相对链接/图片:目标文件或目录必须存在
#   - 指向 .md 的 #锚点:目标文件里必须有对应标题(按 GitHub 规则生成 slug)
#   - 外链(http/https):只列出,不发请求
#   - 代码块与行内代码里的内容忽略
# 用法:scripts/check-links.sh [仓库根目录]    有死链时退出码为 1
# 依赖:bash、git、python3
set -euo pipefail
ROOT="$(cd "${1:-$(dirname "$0")/..}" && pwd)"
cd "$ROOT"
export ROOT
exec python3 - <<'PY'
import os, re, subprocess, sys
from urllib.parse import unquote

root = os.environ["ROOT"]
SKIP_DIRS = {"node_modules", "target", ".git", "dist"}

def md_files():
    try:
        out = subprocess.run(["git", "ls-files", "-co", "--exclude-standard", "*.md"],
                             capture_output=True, text=True, check=True).stdout.split("\n")
        files = [f for f in out if f and not set(f.split("/")) & SKIP_DIRS]
        if files:
            return sorted(set(files))
    except Exception:
        pass
    res = []
    for d, ds, fs in os.walk("."):
        ds[:] = [x for x in ds if x not in SKIP_DIRS]
        res += [os.path.join(d, f)[2:] for f in fs if f.endswith(".md")]
    return sorted(res)

def strip_code(text):
    out, fence = [], None
    for line in text.split("\n"):
        m = re.match(r"^\s*(`{3,}|~{3,})", line)
        if m:
            tok = m.group(1)
            if fence is None:
                fence = tok[0]
            elif tok[0] == fence:
                fence = None
            out.append("")
            continue
        out.append("" if fence else re.sub(r"`[^`\n]*`", "", line))
    return "\n".join(out)

def slug(h):
    h = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", h)
    h = re.sub(r"[`*_~]", "", h).strip().lower()
    h = re.sub(r"[^\w\- ]", "", h)
    return h.replace(" ", "-")

anchor_cache = {}
def anchors(path):
    if path in anchor_cache:
        return anchor_cache[path]
    seen, res = {}, set()
    try:
        text = strip_code(open(path, encoding="utf-8").read())
    except Exception:
        anchor_cache[path] = res
        return res
    for line in text.split("\n"):
        m = re.match(r"^#{1,6}\s+(.*?)\s*#*\s*$", line)
        if m:
            s = slug(m.group(1))
            n = seen.get(s, 0)
            seen[s] = n + 1
            res.add(s if n == 0 else f"{s}-{n}")
    anchor_cache[path] = res
    return res

LINK = re.compile(r"!?\[[^\]]*\]\(\s*<?([^)\s>]+)>?(?:\s+\"[^\"]*\")?\s*\)")
REFDEF = re.compile(r"^\s{0,3}\[[^\]]+\]:\s*<?(\S+?)>?(?:\s|$)", re.M)
HTMLSRC = re.compile(r"<(?:img|a)\b[^>]*?\b(?:src|href)=\"([^\"]+)\"", re.I)
AUTO = re.compile(r"<(https?://[^>\s]+)>")

broken, external, checked = [], [], 0
for f in md_files():
    text = strip_code(open(f, encoding="utf-8").read())
    targets = []
    for rx in (LINK, REFDEF, HTMLSRC):
        for m in rx.finditer(text):
            targets.append((text.count("\n", 0, m.start()) + 1, m.group(1)))
    for m in AUTO.finditer(text):
        targets.append((text.count("\n", 0, m.start()) + 1, m.group(1)))
    seen_t = set()
    for line, t in targets:
        if (line, t) in seen_t:
            continue
        seen_t.add((line, t))
        if re.match(r"^(https?:)?//", t):
            external.append((f, line, t))
            continue
        if re.match(r"^[a-zA-Z][a-zA-Z0-9+.-]*:", t):  # mailto: 等
            continue
        checked += 1
        path, _, frag = t.partition("#")
        path = unquote(path.split("?")[0])
        if path == "":
            dest = f
        elif path.startswith("/"):
            dest = os.path.normpath(os.path.join(root, path.lstrip("/")))
        else:
            dest = os.path.normpath(os.path.join(os.path.dirname(f) or ".", path))
        if not os.path.exists(dest):
            broken.append((f, line, t, "目标不存在"))
            continue
        if frag and dest.endswith(".md") and os.path.isfile(dest):
            if slug(unquote(frag)) not in anchors(dest):
                broken.append((f, line, t, "锚点不存在"))

print(f"检查了 {len(md_files())} 个 .md,{checked} 个相对链接/图片")
if external:
    print(f"\n外链(仅列出,不请求):{len(external)}")
    for f, l, t in external:
        print(f"  {f}:{l}  {t}")
if broken:
    print(f"\n死链:{len(broken)}")
    for f, l, t, why in broken:
        print(f"  {f}:{l}  {t}  ({why})")
    sys.exit(1)
print("\n相对链接全部有效")
PY
