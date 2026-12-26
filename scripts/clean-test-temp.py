r"""清扫测试残留的 tempfile 临时目录（BUG 2026-12-06 泄漏的兜底收口）。

只删临时根（默认 %TEMP%，可 --root 改）下名字形如 `.tmpXXXXXX` 或
`nbws-XXXXXX` 的**目录**——前者是 tempfile crate 默认前缀（`.tmp` + 6 位
字母数字），后者是本仓 test-harness 在 NEMESIS_UAT_WS_ROOT 迁根形态的
Builder 前缀（同样 + 6 位随机尾，套件被杀/韧性删除重试耗尽时留树）。
文件、junction、符号链接、名字不合形态的一律不碰。

安全闸：
- 年龄闸：目录自身 mtime 与全部**条目（递归）**的 mtime 都早于截止
  （默认 7 天，`--min-age-days` 可调）才删；任何一个条目太新 = 保守跳过
  （递归是因为就地修改深层文件不刷新父目录 mtime，只查一层会漏）。时间戳
  取权威值 `os.lstat`：Windows 目录索引里的时间戳副本惰性刷新，刚被动过的
  目录在那份副本里可能还是旧值。
- 顶层同名 reparse point（junction / symlink / 挂载点）与同名文件一样
  只记账**永不触碰**：链接不是泄漏树，删它破坏的是别人的名字空间入口，
  且对 reparse 根做树遍历会 scandir 进目标树把真实内容当垃圾删掉。
  树内遇到的 reparse point 才只删链接本身，目标树不动。
- 瞬时锁重试（AV / 索引器句柄是常态）：每个删除动作独立重试后退避。
- 只读位清除后再删。
- 长路径（Windows）：年龄闸遍历与删除全程带 `\\?\` 前缀（泄漏树深、路径长
  是常态）。只给删除侧挂前缀不够——系统没开长路径的机器上，年龄闸对深树的
  scandir 直接失败，被当成「不够老」永久保留，而那恰是本脚本最该清的树。
  非 Windows 原样按绝对路径处理（`\\?\` 是 Windows 私有形态，照拼上去每个
  路径都不存在）。

用法：
  python -I scripts/clean-test-temp.py --dry-run              # 只预览
  python -I scripts/clean-test-temp.py                        # 实删（默认 7 天）
  python -I scripts/clean-test-temp.py --min-age-days 30      # 收紧年龄闸
  python -I scripts/clean-test-temp.py --root D:\tmp            # 换根（自测/取证用）
  python -I scripts/clean-test-temp.py --self-test            # 沙箱自测，不碰真实 TEMP

退出码：0 = 命中条目全部删除成功；1 = 存在删除失败条目（附清单）；
2 = 用法错误（--min-age-days 非正有限数 / --root 不是目录）。
"""

import argparse
import math
import os
import re
import stat
import sys
import tempfile
import time

if os.name == "nt":
    import _winapi  # noqa: F401  (junction 自测用，缺席时诚实跳过该场景)

sys.stdout.reconfigure(encoding="utf-8")

# tempfile crate：`.tmp` + 6 位 [A-Za-z0-9]（实录样本 .tmp00mrc2 /
# .tmp02VCsP 均此形态）；`nbws-` + 6 位 = 本仓 test-harness 的
# NEMESIS_UAT_WS_ROOT 迁根形态（test-harness/src/lib.rs Builder prefix）。
# 名字不合形态 = 不是本清单的目标，永不触碰。
NAME_RE = re.compile(r"^(?:\.tmp|nbws-)[A-Za-z0-9]{6}$")

REPARSE_ATTR = 0x400  # FILE_ATTRIBUTE_REPARSE_POINT

LONG_PREFIX = "\\\\?\\"


def longpath(p):
    r"""统一加 `\\?\` 前缀（已带则原样），绕开 MAX_PATH 与泄漏深树。
    UNC 路径（\\server\share\...）必须转 `\\?\UNC\...` 形态——直接拼
    `\\?\` 前缀对 UNC 无效（每个 API 调用都会 WinError）。
    非 Windows 原样返回绝对路径：`\\?\` 是 Windows 私有形态，照拼上去每个
    路径都不存在，而 rmtree_nofollow 把 lstat 的 NotFound 当「已删净」——
    一个目录都没删却打出 deleted n/n（2026-12-26 Linux 自测实录）。"""
    p = os.path.abspath(p)
    if os.name != "nt":
        return p
    if p.startswith(LONG_PREFIX):
        return p
    if p.startswith("\\\\"):
        return "\\\\?\\UNC\\" + p[2:]
    return LONG_PREFIX + p


def is_reparse(st, path):
    """junction / 符号链接 / 挂载点判定：reparse attribute 即是（不细分
    tag——任何 reparse 形态都只删链接本身，绝不深入）；POSIX 落 islink。"""
    if getattr(st, "st_file_attributes", 0) & REPARSE_ATTR:
        return True
    return os.path.islink(path)


def is_old_enough(dir_path, cutoff):
    """目录自身 + 全部条目（递归）的 mtime 都早于 cutoff 才算够老。任何
    条目 stat 失败 = 保守判不够老（删错 7 天内的现场比少删一棵树贵）。
    递归而非只看直接子条目：目录 mtime 只在直接子条目增删时刷新，**就地
    修改深层文件不刷新任何父目录 mtime**——只查一层会让「整树看似全老、
    深处日志一小时前还在写」的树过闸（四轮审查 2026-12-26 抓出）。
    junction / 符号链接条目跳过：只删链接本身，绝不读目标树的任何状态。
    遍历走 longpath（与删除侧同前缀，scandir 的 child.path 继承）：年龄闸
    若用普通路径，系统没开长路径时对深树的 scandir 失败会被下面的保守分支
    判成「不够老」——最该清的深树永远清不到。"""
    dir_path = longpath(dir_path)
    try:
        st = os.lstat(dir_path)
    except OSError:
        return False
    if is_reparse(st, dir_path):
        return st.st_mtime < cutoff
    if st.st_mtime >= cutoff:
        return False
    stack = [dir_path]
    while stack:
        cur = stack.pop()
        try:
            with os.scandir(cur) as it:
                for child in it:
                    try:
                        # os.lstat 而非 child.stat()：Windows 上 DirEntry.stat
                        # 读的是父目录索引里的时间戳副本，NTFS 对它惰性刷新——
                        # 目录刚建过/删过子条目，真实 mtime 已是现在，索引里
                        # 还是旧值，要到该目录下次被打开才更新（2026-12-26
                        # 实测）。拿旧值判龄会把刚被动过的树当成够老。
                        cst = os.lstat(child.path)
                    except OSError:
                        return False
                    if is_reparse(cst, child.path):
                        continue  # 链接自身 mtime 不代表目标活性，不深入
                    if cst.st_mtime >= cutoff:
                        return False
                    if stat.S_ISDIR(cst.st_mode):
                        stack.append(child.path)
        except OSError:
            return False
    return True


def clear_readonly(path):
    """清只读位（Windows 上只读文件删不掉；目录只读属性不影响 rmdir，
    顺手清掉无害）。失败不抛——删除动作自己会失败并记账。
    reparse point 跳过：os.chmod 在 Windows 上对链接的跟随行为随版本实现
    变，清位可能落到目标树的目录上——违反「目标树不动」承诺（Rust 孪生
    clear_readonly 同款守卫：链接只删本体，不碰目标权限位）。"""
    try:
        st = os.lstat(path)
    except OSError:
        return
    if is_reparse(st, path):
        return
    try:
        os.chmod(path, st.st_mode | stat.S_IWRITE)
    except OSError:
        pass


def remove_with_retry(path, is_dir, attempts=6, delay=0.25):
    """单个删除动作：退避重试瞬时锁（WinError 5 拒绝访问 / 32 共享冲突
    是 AV 与索引器的常态形态）。全部重试耗尽仍失败 = False。"""
    last = None
    for i in range(attempts):
        try:
            if is_dir:
                os.rmdir(path)
            else:
                os.unlink(path)
            return True
        except FileNotFoundError:
            return True  # 已被并发清扫掉 = 目标达成
        except OSError as e:
            last = e
            clear_readonly(path)
            if i < attempts - 1:
                time.sleep(delay * (i + 1))
    print(f"  !! remove failed: {path} ({last})")
    return False


def rmtree_nofollow(root, attempts=6, delay=0.25):
    """自写递归删除：后序遍历、reparse point 只删链接本身、每层独立重试。
    返回 True = 整树删净。任一子项重试耗尽 = 立即放弃该树（不硬刚）。
    根本身是 reparse point = 拒删并失败记账（fail-safe：正常入口
    collect_candidates 已把 reparse 根挡在删除流程外，此守卫防未来调用方
    绕过收集层直接把链接喂进来——scandir reparse 根会深入目标树）。"""
    root = longpath(root)
    try:
        rst = os.lstat(root)
    except FileNotFoundError:
        return True
    except OSError as e:
        print(f"  !! lstat failed: {root} ({e})")
        return False
    if is_reparse(rst, root):
        print(f"  !! refusing to delete reparse-point root: {root}")
        return False
    try:
        entries = list(os.scandir(root))
    except FileNotFoundError:
        return True
    except OSError as e:
        print(f"  !! scandir failed: {root} ({e})")
        return False
    for entry in entries:
        full = entry.path
        try:
            st = entry.stat(follow_symlinks=False)
        except FileNotFoundError:
            continue
        except OSError as e:
            print(f"  !! stat failed: {full} ({e})")
            return False
        if is_reparse(st, full):
            # 只删链接本身，绝不深入。is_dir 按 st_mode 分派：目录 junction
            # 走 rmdir；文件型 symlink（Windows）与任何 symlink（POSIX）必须
            # unlink——rmdir 对非目录形态必败（NotADirectoryError），重试
            # 耗尽后会整树放弃。
            if not remove_with_retry(full, stat.S_ISDIR(st.st_mode), attempts, delay):
                return False
        elif stat.S_ISDIR(st.st_mode):
            if not rmtree_nofollow(full, attempts, delay):
                return False
        else:
            if not remove_with_retry(full, False, attempts, delay):
                return False
    try:
        st = os.lstat(root)
    except FileNotFoundError:
        return True
    return remove_with_retry(root, stat.S_ISDIR(st.st_mode), attempts, delay)


def tree_size(root):
    """整树字节数（不跟随 reparse point；stat 失败的条目计 0 并继续）。
    根本身是 reparse point = 返回 0（绝不读目标树）。"""
    total = 0
    root = longpath(root)
    try:
        if is_reparse(os.lstat(root), root):
            return 0
    except OSError:
        return 0
    stack = [root]
    while stack:
        cur = stack.pop()
        try:
            with os.scandir(cur) as it:
                for entry in it:
                    try:
                        st = entry.stat(follow_symlinks=False)
                    except OSError:
                        continue
                    if is_reparse(st, entry.path):
                        continue  # 链接不深入也不计目标体积
                    if stat.S_ISDIR(st.st_mode):
                        stack.append(entry.path)
                    else:
                        total += st.st_size
        except OSError:
            continue
    return total


def collect_candidates(root):
    """根下一层：名字命中形态的**真目录**才算删除候选。同名 reparse point
    （junction / symlink / 挂载点）与同名文件分开记账、永不触碰——reparse
    根若进删除流程，树遍历会 scandir 进目标树把真实内容当垃圾删掉；链接
    是别人的名字空间入口，不是本脚本要清的泄漏树。注意判定顺序：reparse
    判定必须在 S_ISDIR 之前（目录 junction 的 st_mode 本身带目录位）。"""
    dirs, files, reparse = [], [], []
    with os.scandir(root) as it:
        for entry in it:
            if not NAME_RE.match(entry.name):
                continue
            try:
                st = entry.stat(follow_symlinks=False)
            except OSError:
                continue
            if is_reparse(st, entry.path):
                reparse.append(entry.path)
            elif stat.S_ISDIR(st.st_mode):
                dirs.append(entry.path)
            else:
                files.append(entry.path)
    return dirs, files, reparse


def run(root, min_age_days, dry_run):
    cutoff = time.time() - min_age_days * 86400
    dirs, files, reparse = collect_candidates(root)
    print(f"root: {root}")
    print(f"candidates (dirs named .tmpXXXXXX / nbws-XXXXXX): {len(dirs)}; matching files (never touched): {len(files)}; matching reparse links (never touched): {len(reparse)}")
    for r in reparse:
        print(f"  reparse kept (link only, target untouched): {r}")

    to_delete, kept_new = [], 0
    for i, d in enumerate(dirs, 1):
        if is_old_enough(d, cutoff):
            to_delete.append(d)
        else:
            kept_new += 1
        if i % 2000 == 0:
            print(f"  age-scanned {i}/{len(dirs)} ...")

    freed = 0
    for d in to_delete:
        freed += tree_size(d)
    mb = freed / (1024 * 1024)

    verb = "WOULD DELETE" if dry_run else "DELETING"
    print(f"{verb}: {len(to_delete)} dirs, ~{mb:.1f} MB (kept too-new: {kept_new})")
    if dry_run:
        return 0

    deleted, failed = 0, []
    for i, d in enumerate(to_delete, 1):
        if rmtree_nofollow(d):
            deleted += 1
        else:
            failed.append(d)
        if i % 500 == 0:
            print(f"  deleted {i}/{len(to_delete)} ...")

    print(f"done: deleted {deleted}/{len(to_delete)} dirs, ~{mb:.1f} MB freed, too-new kept {kept_new}")
    if failed:
        print(f"FAILED ({len(failed)}), first 20:")
        for d in failed[:20]:
            print(f"  {d}")
        return 1
    return 0


# ---------------------------------------------------------------------------
# 自测：全部场景在自建的 scratch 根里演，绝不触碰真实 %TEMP%。
# ---------------------------------------------------------------------------

# (名字, 目录够老?, {相对路径: (内容, 文件够老?)}, 期望 deleted/kept)
SELFTEST_CASES = [
    (".tmpAaa001", True, {}, "deleted"),  # 空树，够老
    (".tmpBbb002", False, {}, "kept"),  # 目录本身太新
    (".tmpCcc003", True, {"fresh.txt": ("new", False)}, "kept"),  # 目录老但里有新文件
    (".tmpDdd004", True, {"old/nested/deep.txt": ("deep", True), "ro.txt": ("ro", True)}, "deleted"),
    (".tmpFff009", True, {"deep/a/b/late.txt": ("late", False)}, "kept"),  # 深层文件新：目录 mtime 全老也拦
    ("nbws-AbCd01", True, {}, "deleted"),  # nbws- 形态（NEMESIS_UAT_WS_ROOT 迁根树落跑形态），够老必删
    ("nbws-toolong", True, {}, "kept"),  # 名字不合形态（尾巴 7 位）：永不触碰
    (".tmpEee0055", True, {}, "kept"),  # 尾巴 7 位：形态不合
    (".tmpfff006", True, {"sub/inner.txt": ("x", True)}, "deleted"),
    (".tmpDeep01", True, {}, "deleted"),  # 超 MAX_PATH 深树（内容下方单独搭），够老必删
    # 整树全老，只有中间目录刚被动过（下方单独戳）：年龄闸必须判不够老
    (".tmpTch001", True, {"old/a/b/leaf.txt": ("deep", True)}, "kept"),
]


def backdate(path, days=30):
    o = time.time() - days * 86400
    os.utime(path, (o, o))


def make_selftest_root(root):
    """在给定 scratch 根下搭自测现场。返回 junctions_created。

    scratch 根由调用方（selftest）创建并持有——建现场中途 raise 时调用方
    仍能负责处置（名字不合 NAME_RE，本脚本自己都不会清它）。"""
    def touch(path, old, content=""):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(content)
        if old:
            backdate(path)

    for name, old, files, _expect in SELFTEST_CASES:
        d = os.path.join(root, name)
        os.makedirs(d, exist_ok=True)
        for rel, (content, f_old) in files.items():
            touch(os.path.join(d, rel), f_old, content)
        if old:
            # 自底向上把整棵树里的**目录**拨老（写内容会刷新中间目录 mtime，
            # 不拨则年龄闸把整树判成太新）；文件按自身 flag 已处理。
            for cur, subdirs, _f in os.walk(d):
                for sd in subdirs:
                    backdate(os.path.join(cur, sd))
            backdate(d)

    # 只读文件场景：.tmpDdd004/ro.txt 拨只读位。
    ro = os.path.join(root, ".tmpDdd004", "ro.txt")
    os.chmod(ro, stat.S_IREAD)

    # 超 MAX_PATH 深树场景（.tmpDeep01）：泄漏树深、路径长是常态。建树与拨老
    # 全程走 longpath——系统没开长路径的机器上，不加前缀连建树都失败。必须
    # 搭完整条链再**自底向上**拨老：建子目录会刷新父目录的 mtime，边建边拨
    # 会让每个中间层都被下一层刷回「现在」（2026-12-26 自测实录）。
    old_ts = time.time() - 30 * 86400
    deep_root = os.path.join(root, ".tmpDeep01")
    chain = []
    cur = deep_root
    while len(cur) < 300:
        cur = os.path.join(cur, "s" * 40)
        os.makedirs(longpath(cur), exist_ok=True)
        chain.append(cur)
    leaf = os.path.join(cur, "leaf.txt")
    with open(longpath(leaf), "w", encoding="utf-8") as f:
        f.write("deep")
    os.utime(longpath(leaf), (old_ts, old_ts))
    for d in reversed(chain):
        os.utime(longpath(d), (old_ts, old_ts))
    os.utime(longpath(deep_root), (old_ts, old_ts))
    if len(leaf) <= 260 or not os.path.exists(longpath(leaf)):
        raise RuntimeError(f"deep fixture not built as expected: {leaf}")

    # 「刚被动过」场景（.tmpTch001）：整树全老，只有中间目录 old/a 里刚建过
    # 又删掉一个子目录——真实 mtime 是现在。Windows 的目录索引时间戳是惰性
    # 刷新的：父目录索引里 old/a 的那份还是旧值，要到 old/a 下次被打开才更新。
    # 活着的树可能正是这个形态（最近只发生过删除），年龄闸必须判它不够老。
    poke = os.path.join(root, ".tmpTch001", "old", "a", "poke")
    os.mkdir(poke)
    os.rmdir(poke)

    # junction 场景：链接名命中候选形态，指向 root/target/（含存活文件）。
    # 顶层 reparse point 是「永不触碰」候选——两个链接无论多老都必须存活，
    # 目标树必须原样（旧版把老链接当删除候选，而树遍历会误入目标树删真实
    # 内容，正是本守卫要钉死的行为）。
    target = os.path.join(root, "target")
    os.makedirs(target, exist_ok=True)
    with open(os.path.join(target, "keepme.txt"), "w", encoding="utf-8") as f:
        f.write("must survive")

    junctions_created = False
    if os.name == "nt":
        try:
            _winapi.CreateJunction(target, os.path.join(root, ".tmpJnk007"))
            _winapi.CreateJunction(target, os.path.join(root, ".tmpJnk008"))
            junctions_created = True
        except (AttributeError, OSError) as e:
            print(f"  (self-test) junction scenarios skipped honestly: {e}")

    # 顶层散文件形态：.tmpGgg007 是**文件**——只记账不删。
    with open(os.path.join(root, ".tmpGgg007"), "w", encoding="utf-8") as f:
        f.write("i am a file")
    return junctions_created


def selftest():
    root = tempfile.mkdtemp(prefix="nb-clean-selftest-")
    failures = []
    keep_scene = False  # True = 断言失败轮：scratch 根保留取证（finally 不删）

    def bail():
        """带清单收场并保留现场（finally 按 keep_scene 跳过清理）。"""
        nonlocal keep_scene
        keep_scene = True
        print("SELF-TEST FAILED:")
        for f in failures:
            print(f"  {f}")
        print(f"scratch root kept for forensics: {root}")
        return 1

    try:
        try:
            junctions_created = make_selftest_root(root)
        except Exception as e:
            # 建现场失败 = 确定性的夹具代码缺陷（如深树 fixture 的自检
            # raise），异常即全部证据；现场没有取证价值，且 scratch 根名字
            # 不合 NAME_RE（本脚本自己都不会清它）——按「断根」纪律删除，
            # 不留永久泄漏。
            print(f"SELF-TEST FAILED: scratch root build error: {e!r}")
            return 1

        # 首次接触判龄——必须在任何遍历之前做：dry-run 的遍历会把目录索引里的
        # 时间戳刷成权威值，之后再查旧实现也能查对。.tmpTch001 整树全老、
        # 只有中间目录 old/a 刚被动过，年龄闸此刻就得判它不够老（Windows 上
        # 读 DirEntry.stat 拿到的是索引里的旧值，只有 os.lstat 是权威值）。
        touched = os.path.join(root, ".tmpTch001")
        if is_old_enough(touched, time.time() - 7 * 86400):
            failures.append(
                ".tmpTch001: freshly-touched mid-dir judged old enough on first "
                "touch (age gate read stale directory-index timestamps, not lstat)"
            )

        # 先 dry-run：什么都不该被删。断言折进 failures 而非裸 assert——
        # assert 抛异常会绕过 failures 列表，finally 把本该保留取证的现场
        # 删掉、并以裸 traceback 收场（七轮复查 2026-12-26 抓出）。
        rc = run(root, min_age_days=7, dry_run=True)
        survivors = os.listdir(root)
        missing = [c[0] for c in SELFTEST_CASES if c[0] not in survivors]
        if rc != 0:
            failures.append(f"dry-run exit {rc}")
        if missing:
            failures.append(f"dry-run deleted something: {missing}")
        if failures:
            # dry-run 阶段已破约（该删的没删 / 不该删的删了）：后续实删
            # 结果无意义，直接带清单收场。
            return bail()

        # 实删（失败条目清单 run() 自己已打印）。
        rc = run(root, min_age_days=7, dry_run=False)
        if rc != 0:
            failures.append(f"real run exit {rc}")

        for name, _old, _files, expect in SELFTEST_CASES:
            gone = not os.path.exists(os.path.join(root, name))
            if expect == "deleted" and not gone:
                failures.append(f"{name}: expected deleted, still present")
            if expect == "kept" and gone:
                failures.append(f"{name}: expected kept, was deleted")

        # junction（顶层 reparse 候选）：两个链接本体都必须存活（lexists 不
        # 跟随），目标树在两种结局下都必须原样。
        if os.path.isdir(os.path.join(root, "target")):
            if not os.path.isfile(os.path.join(root, "target", "keepme.txt")):
                failures.append("target/keepme.txt: junction target tree was damaged")
        else:
            failures.append("target/: junction target tree was damaged")
        if os.name == "nt":
            for j in (".tmpJnk007", ".tmpJnk008"):
                if junctions_created and not os.path.lexists(os.path.join(root, j)):
                    failures.append(
                        f"{j}: reparse-link candidate was deleted (top-level links are never touched)"
                    )

        # 顶层散文件：永不删。
        if not os.path.isfile(os.path.join(root, ".tmpGgg007")):
            failures.append(".tmpGgg007: matching FILE was deleted (must keep)")

        # 形态外条目（尾巴 7 位不合形态）：原样——拨老也一样（老不是删的理由，
        # 形态才是唯一准入）。
        if not os.path.exists(os.path.join(root, "nbws-toolong")):
            failures.append("nbws-toolong: non-matching name was deleted")

        if failures:
            return bail()
        print("SELF-TEST PASS")
        return 0
    finally:
        if not keep_scene:
            import shutil

            shutil.rmtree(root, ignore_errors=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    ap.add_argument("--dry-run", action="store_true", help="只统计不删除")
    ap.add_argument("--min-age-days", type=float, default=7.0, help="年龄闸天数（默认 7）")
    ap.add_argument("--root", default=None, help="清扫根（默认 %%TEMP%%）")
    ap.add_argument("--self-test", action="store_true", help="沙箱自测（不碰真实 TEMP）")
    args = ap.parse_args()

    if args.self_test:
        sys.exit(selftest())

    root = args.root or tempfile.gettempdir()
    if not os.path.isdir(root):
        # 用法/环境错误：一个条目都没碰过，按脚本自己的退出码契约归 2
        #（1 = 存在删除失败条目；此处连候选收集都没开始，归 1 会让按
        # 「1=部分删除失败」判读的包装脚本得到错误定性）。
        print(f"root not a directory: {root}")
        sys.exit(2)
    # 年龄闸参数守卫（六轮复查 2026-12-26）：0/负数/NaN/inf 会让 cutoff 落在
    # 现在或未来 → 所有候选（含正在跑的套件现场）全部过闸 = 一轮误删大盘。
    # Rust 孪生没这个风险（它只删自己名下工作区）；本脚本是共享根上的独立
    # 清扫者，必须保守。
    if not math.isfinite(args.min_age_days) or args.min_age_days <= 0:
        print(
            f"--min-age-days 必须是正的有限数（0/负数/NaN/inf 会让年龄闸全过，"
            f"误删活动中的测试现场）: {args.min_age_days}"
        )
        sys.exit(2)
    sys.exit(run(root, args.min_age_days, args.dry_run))


if __name__ == "__main__":
    main()
