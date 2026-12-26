#!/usr/bin/env python3
"""孤儿源文件扫描（BUG-20261224-005 横向排查配套工具）。

逐 crate 从模块树根（lib.rs / main.rs / bin / build.rs / tests / examples /
benches）沿 `mod x;`（含 #[path]、内联模块、cfg 门控）做可达性遍历：源码目录
下不可达的 .rs = 从不参与编译的文件；带 #[test] 的即死测试文件——cargo test
不会编译它，CI 绿也掩盖不了「测试从未跑过」。背景实录：plugins/plugin-desktoppet
的 shell/src/tools/tests.rs（38 个测试）整文件漏 `mod tests;` 声明而 CI 全绿。

用法：python scripts/check-orphan-rs-files.py <repo_root> [<repo_root> ...]
退出码：0 = 干净；1 = 存在孤儿或声明了但文件缺失的模块；2 = 无参调用（零扫描
不做任何检查，loud 拒绝——BUG-20261226-007）。
"""
import os
import re
import sys

sys.stdout.reconfigure(encoding="utf-8")

IDENT = re.compile(r"[A-Za-z_][A-Za-z0-9_]*")
RAW_STR = re.compile(r'b?r(#*)"', re.S)
CHAR_LIT = re.compile(r"'(\\.|[^\\'])'", re.S)
TEST_ATTR = re.compile(r"#\[\s*(?:\w+::)?test(?:\(|\])")


def blank_clean(src):
    """返回与 src 等长的文本：注释与字符串/字符字面量内容置空格（引号保留）。"""
    n = len(src)
    out = list(src)

    def blank(a, b):
        for k in range(a, b):
            if out[k] != "\n":
                out[k] = " "

    i = 0
    while i < n:
        c = src[i]
        if c == "/" and i + 1 < n and src[i + 1] == "/":
            j = src.find("\n", i)
            j = n if j < 0 else j
            blank(i, j)
            i = j
            continue
        if c == "/" and i + 1 < n and src[i + 1] == "*":
            depth, j = 1, i + 2
            while j < n and depth:
                if src.startswith("/*", j):
                    depth += 1
                    j += 2
                elif src.startswith("*/", j):
                    depth -= 1
                    j += 2
                else:
                    j += 1
            blank(i, j)
            i = j
            continue
        if c == "b" or c == "r":
            m = RAW_STR.match(src, i)
            if m:
                close = '"' + m.group(1)
                j = src.find(close, m.end())
                if j < 0:
                    blank(m.end(), n)
                    i = n
                else:
                    blank(m.end(), j)
                    i = j + len(close)
                continue
        if c == '"':
            j = i + 1
            while j < n and src[j] != '"':
                if src[j] == "\\":
                    out[j] = " "
                    if j + 1 < n:
                        out[j + 1] = " "
                    j += 2
                    continue
                j += 1
            blank(i + 1, min(j, n))
            i = j + 1
            continue
        if c == "'":
            m = CHAR_LIT.match(src, i)
            if m:
                blank(i + 1, m.end() - 1)
                i = m.end()
                continue
            i += 1
            continue
        i += 1
    return "".join(out)


def match_balanced(text, open_at, open_ch, close_ch):
    depth, j = 0, open_at
    while j < len(text):
        if text[j] == open_ch:
            depth += 1
        elif text[j] == close_ch:
            depth -= 1
            if depth == 0:
                return j
        j += 1
    return len(text) - 1


def skip_ws(text, i):
    while i < len(text) and text[i].isspace():
        i += 1
    return i


def path_attr(src, clean, spans):
    for a, b in spans:
        m = re.search(r"\bpath\s*=", clean[a:b])
        if not m:
            continue
        q = skip_ws(clean, a + m.end())
        if q < b and clean[q] == '"':
            e = clean.find('"', q + 1)
            if e > 0:
                return src[q + 1:e]
    return None


def children_of(src):
    """文件里的子模块：(name, path_attr, 内联模块栈)。"""
    clean = blank_clean(src)
    kids = []
    attrs = []
    depth = 0
    stack = []
    i, n = 0, len(clean)
    while i < n:
        c = clean[i]
        if c.isspace():
            i += 1
            continue
        if c == "#":
            j = i + 1
            if j < n and clean[j] == "!":
                j += 1
            if j < n and clean[j] == "[":
                k = match_balanced(clean, j, "[", "]")
                attrs.append((j, k))
                i = k + 1
                continue
            i += 1
            continue
        m = IDENT.match(clean, i)
        if m and clean[i:i+2] == "r#":
            m2 = IDENT.match(clean, i + 2)
            if m2:
                i = m2.end()
                continue
        if m:
            if m.group(0) == "mod":
                j = skip_ws(clean, m.end())
                if clean[j:j+2] == "r#":
                    m2 = IDENT.match(clean, j + 2)
                else:
                    m2 = IDENT.match(clean, j)
                if m2:
                    k = skip_ws(clean, m2.end())
                    if k < n and clean[k] == ";":
                        kids.append((m2.group(0), path_attr(src, clean, attrs), tuple(s[0] for s in stack)))
                        attrs = []
                        i = k + 1
                        continue
                    if k < n and clean[k] == "{":
                        stack.append((m2.group(0), depth))
                        depth += 1
                        attrs = []
                        i = k + 1
                        continue
            i = m.end()
            continue
        if c == "{":
            depth += 1
            attrs = []
        elif c == "}":
            depth -= 1
            if stack and stack[-1][1] == depth:
                stack.pop()
            attrs = []
        elif c == ";":
            attrs = []
        i += 1
    return kids


def dir_scope_of(f, root_files, root_dirs):
    """模块文件的目录作用域。"""
    d = os.path.dirname(f)
    base = os.path.basename(f)
    if base == "mod.rs" or f in root_files or d in root_dirs:
        return d
    return os.path.join(d, base[:-3])


def scan_crate(crate, manifest_paths=()):
    src_dirs = [os.path.join(crate, d) for d in ("src", "tests", "benches", "examples", "build")]
    all_files = []
    for d in src_dirs:
        for r, _ds, fs in os.walk(d):
            for f in fs:
                if f.endswith(".rs"):
                    all_files.append(os.path.normpath(os.path.abspath(os.path.join(r, f))))
    roots = []
    root_files = set()
    root_dirs = set()
    for rel in manifest_paths:
        p = os.path.normpath(os.path.abspath(os.path.join(crate, rel.replace("/", os.sep))))
        if os.path.isfile(p):
            roots.append(p)
            root_files.add(p)
    for p in (os.path.join(crate, "src", "lib.rs"), os.path.join(crate, "src", "main.rs"), os.path.join(crate, "build.rs")):
        if os.path.isfile(p):
            roots.append(os.path.normpath(os.path.abspath(p)))
            root_files.add(os.path.normpath(os.path.abspath(p)))
    for sub in ("src/bin", "tests", "benches", "examples"):
        d = os.path.join(crate, sub)
        if not os.path.isdir(d):
            continue
        root_dirs.add(os.path.normpath(os.path.abspath(d)))
        for r, _ds, fs in os.walk(d):
            for f in fs:
                if not f.endswith(".rs"):
                    continue
                if r == d or f == "main.rs":
                    roots.append(os.path.normpath(os.path.abspath(os.path.join(r, f))))
                    root_files.add(os.path.normpath(os.path.abspath(os.path.join(r, f))))
    reached = {}
    missing = []
    queue = list(roots)
    while queue:
        f = os.path.normpath(os.path.abspath(queue.pop()))
        if f in reached:
            continue
        try:
            src = open(f, encoding="utf-8", errors="replace").read()
        except OSError:
            continue
        reached[f] = True
        scope = dir_scope_of(f, root_files, root_dirs)
        for name, pattr, inline in children_of(src):
            if pattr is not None:
                base = os.path.join(scope, *inline) if inline else os.path.dirname(f)
                cands = [os.path.normpath(os.path.join(base, pattr))]
            else:
                base = os.path.join(scope, *inline) if inline else scope
                cands = [os.path.join(base, name + ".rs"), os.path.join(base, name, "mod.rs")]
            cands = [os.path.normpath(c) for c in cands]
            hit = next((c for c in cands if os.path.isfile(c)), None)
            if hit:
                queue.append(hit)
            else:
                missing.append((os.path.relpath(f, crate).replace("\\", "/"), name, pattr))
    orphans = []
    for f in sorted(all_files):
        if f in reached:
            continue
        try:
            src = open(f, encoding="utf-8", errors="replace").read()
        except OSError:
            src = ""
        tests = len(TEST_ATTR.findall(src))
        orphans.append((os.path.relpath(f, crate).replace("\\", "/"), tests, src.count("\n") + 1))
    return len(all_files), len(reached), orphans, missing


def main():
    # BUG-20261226-007：无参调用 = for 循环零执行静默 exit 0（空转假绿——
    # 验证命令漏传 <repo_root> 时拿到的绿是零扫描的绿）。无参 loud 拒绝。
    if len(sys.argv) < 2:
        print(
            "usage: python check-orphan-rs-files.py <repo_root> [<repo_root> ...]",
            file=sys.stderr,
        )
        sys.exit(2)
    for root in sys.argv[1:]:
        manifests = []
        for r, ds, fs in os.walk(root):
            ds[:] = [d for d in ds if d not in ("target", "node_modules", ".git")]
            if "Cargo.toml" in fs:
                manifests.append(os.path.join(r, "Cargo.toml"))
        manifests.sort(key=str.lower)
        total_files = total_reached = 0
        crates_flagged = 0
        print("== root %s: %d 个 Cargo.toml" % (root, len(manifests)))
        for mf in manifests:
            crate = os.path.dirname(mf)
            try:
                text = open(mf, encoding="utf-8", errors="replace").read()
            except OSError:
                continue
            if re.search(r"^\s*\[package\]", text, re.M) is None:
                continue
            norm = crate.replace("/", "\\")
            if "\\.coding-bench\\" in norm or "\\log\\" in norm:
                continue
            n_all, n_reached, orphans, missing = scan_crate(crate, re.findall(r'^\s*path\s*=\s*"([^"]+)"', text, re.M))
            total_files += n_all
            total_reached += n_reached
            if orphans or missing:
                crates_flagged += 1
                rel = os.path.relpath(crate, root).replace("\\", "/")
                print("-- %s: 源文件 %d / 可达 %d / 孤儿 %d / 声明了但文件缺失 %d" % (rel, n_all, n_reached, len(orphans), len(missing)))
                for f, tests, lines in orphans:
                    print("   ORPHAN tests=%-4d lines=%-6d %s" % (tests, lines, f))
                for f, name, pattr in missing:
                    print("   MISSING-MOD %s -> mod %s path=%s" % (f, name, pattr))
        print("== 合计：源文件 %d / 可达 %d / 有孤儿或缺模块的 crate %d" % (total_files, total_reached, crates_flagged))
        if crates_flagged:
            sys.exit(1)


if __name__ == "__main__":
    main()
