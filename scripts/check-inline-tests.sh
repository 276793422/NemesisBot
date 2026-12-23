#!/usr/bin/env bash
# check-inline-tests.sh —— 生产文件内联测试扫描（防回归检查）
#
# 纪律来源：2026-07-17 起「测试代码放独立文件」（<stem>/tests.rs + `#[cfg(test)] mod tests;` 声明）。
# 本脚本扫描四种违规形态：
#   A. #[cfg(test)] mod xxx { …带body… }      —— 内联测试模块
#   B. 裸 #[test] fn                           —— 生产文件里的测试函数
#   C. 裸 #[tokio::test] fn                    —— 同上（异步形态）
#   D. #[cfg(all(test,…))] mod xxx { …带body… } —— feature 门控内联测试模块
#   E. #[cfg(any(test,…))] mod xxx { …带body… } —— 同 D（any 门控；2026-11-06
#      补齐：正则此前只认 all(，any(test, feature) 形态的带 body mod 漏网
#      ——实存实例 nemesis-memory lib.rs __test_fixture，已随本次同步迁独立文件）
#   F. #[cfg(test)] mod xxx { …带body… } 同行形态（mod 头与 cfg 属性同一行；
#      2026-11-28 BUG-20261128-037 补齐：旧判定只看 cfg 行的**后续**行，
#      同行带体 mod 全量逃逸；同行分号声明 mod xxx; 仍合法不算违规）
#   G. cfg(test) 系属性与 mod 头之间的「属性行带尾注释」/「单行块注释」
#      （2026-11-28 BUG-20261128-037 补齐：旧跳过循环只认纯属性行与纯行注释，
#      #[allow(dead_code)] // fixture 形态使跳过中断 → 后续 mod 头永不被检查；
#      跨行属性/跨行块注释仍不覆盖——需真属性解析，留档边界）
#   H. mod 名与 { 之间的尾随注释 / mod 头不带同行大括号
#      （2026-12-23 BUG-20261223-031 补齐三形态：mod tests /* x */ { 同行体、
#      mod tests /* x */ 换行{ 与 mod tests // c 换行{（尾注释断行）、
#      #[cfg(test)] mod tests 换行{（属性+mod 头同行无括号——旧 F 形态只认
#      同行 {，跳过循环从下一行起错过 mod 头）；mod 头带分号声明仍合法；
#      跨行块注释仍是留档边界）
#
# 合法形态（不算违规）：
#   - `#[cfg(test)] mod xxx;`（分号结尾的声明，指向独立测试文件）
#   - 文件本身就是测试文件：tests.rs / *_tests.rs / 位于 tests/ 目录下
#   - Cargo.toml 里 [[test]] path = "..." 显式声明的测试 target 文件
#   - *_acceptance.rs（coding-bench 隐藏验收测试载荷——数据性质，注入被测夹具
#     由验收流程编译，不进本仓任何编译单元；2026-10-15）
#
# 性能注记（2026-10-22 单进程重写）：旧版逐文件孵化 perl+sed+grep+子 shell
# （每文件 4 个进程 × 数千文件，Windows 进程创建开销下 10 分钟级，多次卡死
# 门禁流水）；现把整个扫描连同 [[test]] 白名单解析全部搬进单个 perl 进程
# （Cargo.toml 解析按 package 根缓存），数千文件秒级完成。语义与旧版逐条
# 对齐（四形态正则、白名单规则、输出格式、退出码均不变）。
#
# 用法：bash scripts/check-inline-tests.sh
#   （测试可用环境变量 CHECK_INLINE_ROOTS 覆盖扫描根目录；CI 不传 = 默认四目录）
# 退出码：0 = 无违规；1 = 有违规（输出逐条违规供人工确认）
set -uo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"

if [ -n "${CHECK_INLINE_ROOTS:-}" ]; then
  read -r -a ROOTS <<< "$CHECK_INLINE_ROOTS"
else
  ROOTS=("$ROOT/crates" "$ROOT/nemesisbot" "$ROOT/test-tools" "$ROOT/plugins")
fi

# 扫描范围：crates、nemesisbot、test-tools、plugins 的全部 .rs（含 build.rs）
CANDIDATES="$(find "${ROOTS[@]}" \
  -name '*.rs' -not -path '*/target/*' -not -path '*/node_modules/*' 2>/dev/null | sort)"

RESULT="$(printf '%s\n' "$CANDIDATES" | perl -e '
use strict; use warnings;

my @files = map { chomp; $_ } <STDIN>;
my %cache;    # pkg_root => [declared [[test]] relpaths]
my ($total, $found) = (0, 0);

# 文件所属 package 根（最近的有 Cargo.toml 的祖先目录）
sub pkg_root_of {
    my ($f) = @_;
    (my $d = $f) =~ s{[\\/][^\\/]*$}{};
    while ($d =~ m{/} && $d ne "/" && $d ne ".") {
        return $d if -f "$d/Cargo.toml";
        $d =~ s{[\\/][^\\/]*$}{};
    }
    return undef;
}

# 某 package Cargo.toml 中 [[test]] 声明的 path（相对 package 根，posix 化）。
# 块范围语义：[[test]] 头开启；**任何其他节头关闭**——单括号 [section] 与
# 双括号 [[bin]]/[[bench]] 等均关块（BUG-20261212-050：旧形态只关单括号，
# [[test]] 后随 [[bin]] 的 path 行被吞进豁免名单 → bin 目标文件内联违规
# 逃逸=门禁假阴性，夹具实证）；连续多个 [[test]] 块由同一开关覆盖。
sub declared_test_paths {
    my ($root) = @_;
    return @{ $cache{$root} } if exists $cache{$root};
    my @paths;
    if (open my $fh, "<", "$root/Cargo.toml") {
        my $in_block = 0;
        while (my $ln = <$fh>) {
            if ($ln =~ /^\s*\[\[test\]\]/) { $in_block = 1; next; }
            if ($ln =~ /^\s*\[\[/)         { $in_block = 0; next; }  # BUG-20261212-050：[[bin]] 等其他双括号节头也关块
            if ($ln =~ /^\s*\[[^[]/)       { $in_block = 0; next; }
            if ($in_block && $ln =~ /^\s*path\s*=\s*"([^"]*)"/) {
                (my $p = $1) =~ tr{\\}{/};
                push @paths, $p;
            }
        }
        close $fh;
    }
    $cache{$root} = \@paths;
    return @paths;
}

sub is_declared_test_target {
    my ($f) = @_;
    my $root = pkg_root_of($f) or return 0;
    (my $rel = $f) =~ s{^\Q$root\E[\\/]}{};
    $rel =~ tr{\\}{/};
    for my $p (declared_test_paths($root)) { return 1 if $p eq $rel; }
    return 0;
}

for my $f (@files) {
    next unless length $f;
    $total++;
    my $base = $f; $base =~ s{.*[\\/]}{};
    next if $f =~ m{/tests/};                # 合法：tests/ 目录
    next if $base =~ /tests\.rs$/;           # 合法：tests.rs / *_tests.rs
    next if $base =~ /_acceptance\.rs$/;     # 合法：验收测试载荷
    next if is_declared_test_target($f);     # 合法：[[test]] path 声明
    open my $fh, "<", $f or next;
    my @lines = <$fh>;
    close $fh;
    my $viol = 0;
    for (my $i = 0; $i < @lines; $i++) {
        my $ln = $lines[$i];
        # 形态 B/C：裸测试属性（#[test] / #[tokio::test] / 含参形态也计
        # ——2026-09-23 加固：带参 tokio::test 此前漏网）
        if ($ln =~ /^\s*#\[\s*(::)?(tokio::)?test(\([^)]*\))?\s*\]/) {
            print "VIOLATION TESTFN $f:", $i + 1, ": ", $ln; $viol = 1;
        }
        # 形态 A/D/E/F：cfg(test) 系属性后面紧跟「带 body 的 mod」（all/any 门控均计）
        if ($ln =~ /^\s*#\[\s*cfg\(\s*((?:all|any)\()?\s*test/) {
            # 形态 F：mod 头与 cfg 属性同一行（mod 头必须带 { ；分号声明不算；
            # BUG-20261223-031：mod 名与 { 间尾随单行块注释同判）
            if ($ln =~ /^\s*#\[\s*cfg\(\s*((?:all|any)\()?\s*test.*?\)\]\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+\w+\s*(?:\/\*.*?\*\/\s*)*\{/) {
                print "VIOLATION MODBODY $f:", $i + 1, ": ", $ln; $viol = 1;
            }
            # 形态 H：属性+mod 头同行但无同行大括号（体在后续行；
            # BUG-20261223-031：#[cfg(test)] mod tests 换行{ 此前逃逸——F 形态
            # 只认同行 {，跳过循环从下一行起错过 mod 头；尾块注释/行注释
            # 变体同判；分号声明不算）
            elsif ($ln =~ /^\s*#\[\s*cfg\(\s*((?:all|any)\()?\s*test.*?\)\]\s*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+\w+\s*(?:\/\*.*?\*\/\s*)*(?:\/\/.*)?$/) {
                print "VIOLATION MODBODY $f:", $i + 1, ": ", $ln; $viol = 1;
            }
            my $j = $i + 1;
            # 跳过空行、其他属性行（含行尾行/块注释）、纯行注释行、单行块注释行
            # ——BUG-20261128-037：旧正则 (#\[.*\]|\/\/.*)? 对「属性行带尾注释」
            # （#[allow(dead_code)] // fixture）与「单行块注释」不匹配 → 跳过中断
            # → 后续 mod 头永不被检查（fixture 双形态逃逸实证）；跨行属性/跨行
            # 块注释仍不覆盖（需真属性解析，留档边界）
            while ($j < @lines && $lines[$j] =~ /^\s*(#\[.*\]\s*(\/\/.*|\/\*.*\*\/)?|\/\/.*|\/\*.*\*\/)?\s*$/) { $j++ }
        # 形态 A/D/E：cfg(test) 系属性后面紧跟「带 body 的 mod」（all/any 门控
        # 均计；mod 头可见性限定符 pub / pub(crate) / pub(super) / pub(in …)
        # 均计——BUG-20261126-083：旧正则 (pub\s+)? 吃不下 pub(crate) 形态，
        # 三个在库实存违规（security test_capture_sync / chat_dedup 与
        # chat_event_log 的 test_support）全部逃逸 = 门禁假绿，随本次正则加固
        # + 违规迁移一并修复）
            if ($j < @lines && $lines[$j] =~ /^\s*(?:\/\*.*?\*\/\s*)*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+\w+\s*(?:\/\*.*?\*\/\s*)*\{/) {
                print "VIOLATION MODBODY $f:", $j + 1, ": ", $lines[$j]; $viol = 1;
            }
            # mod 名与 { 换行分开的形态（BUG-20261223-031：mod 名行尾块注释/
            # 行注释同判——mod tests /* x */ 换行{ 与 mod tests // c 换行{ 此前逃逸）
            elsif ($j < @lines && $lines[$j] =~ /^\s*(?:\/\*.*?\*\/\s*)*(?:pub(?:\s*\([^)]*\))?\s+)?mod\s+\w+\s*(?:\/\*.*?\*\/\s*)*(?:\/\/.*)?$/) {
                my $k = $j + 1;
                while ($k < @lines && $lines[$k] =~ /^\s*$/) { $k++ }
                if ($k < @lines && $lines[$k] =~ /^\s*\{/) {
                    print "VIOLATION MODBODY $f:", $j + 1, ": ", $lines[$j]; $viol = 1;
                }
            }
        }
    }
    $found++ if $viol;
}

print "----\n";
print "scanned: $total files, violations: $found\n";
exit($found > 0 ? 1 : 0);
')"
RC=$?
printf '%s\n' "$RESULT"

if [ "$RC" -ne 0 ]; then
  echo "RESULT: FAIL（存在生产文件内联测试，请迁移到 <stem>/tests.rs）"
  exit 1
fi
echo "RESULT: PASS"
exit 0
