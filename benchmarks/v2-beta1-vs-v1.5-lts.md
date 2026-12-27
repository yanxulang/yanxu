# 言序 `2.0.0-beta.1` vs `1.5.0 LTS` 基准验收报告

- **测试日期**：2026-12-27
- **测试平台**：Linux `x86_64`（4 vCPU，stripped ELF Release 二进制）
- **对比基线**：
  - `v1.5.0 LTS`：官方 GitHub Release `yanxu-x86_64-unknown-linux-gnu.tar.gz`（`yanxu` + `yanxu-runtime`）
  - `2.0.0-beta.1`：同架构 `cargo build --release --bin yanxu` 与 `cargo build --release --no-default-features --bin yanxu-runtime`
- **复现命令**：

```sh
cargo build --release --bin yanxu
cargo build --release --no-default-features --bin yanxu-runtime
python3 benchmarks/run_benchmarks.py \
  --v2-yanxu target/release/yanxu \
  --v2-runtime target/release/yanxu-runtime \
  --v15-yanxu <v1.5.0-yanxu> \
  --v15-runtime <v1.5.0-yanxu-runtime>
```

---

## 一、二进制体积对比（Linux x86_64 Stripped ELF）

| 二进制目标 | `v1.5.0 LTS` | `2.0.0-beta.1` | 对比说明 |
| --- | ---: | ---: | --- |
| 完整工具链 `yanxu` | `12.65 MiB`（13,263,232 B） | `13.14 MiB`（13,774,816 B） | +3.86%（新增 M8 全套语法、ADT/模式匹配、用户泛型、类型健全化与 `yanxu 迁移` 引擎，同时净减旧树解释器与 ABI v1） |
| 独立运行时 `yanxu-runtime`（`--no-default-features`） | `8.11 MiB`（8,502,752 B） | **`8.19 MiB`**（8,587,192 B） | 较完整 `yanxu` 缩减 **37.7%**；相对 `1.5.0` 仅增 `+0.08 MiB`（`+0.99%`），完整保留 28 个标准库与 V2 全部运行期原语 |

---

## 二、执行吞吐与冷启动延迟对比（多轮中位数）

所有共同工作负载均已核对 `v1.5.0 LTS` 与 `2.0.0-beta.1` 输出逐字节完全一致。

| 工作负载 | 测量内容 | `v1.5.0 LTS` 中位数 | `2.0.0-beta.1` 中位数 | 相对加速 |
| --- | --- | ---: | ---: | ---: |
| `cold_start.yx`（15 轮） | 进程冷启动至 `言 1；` 完成 | `5.008 ms`（min `4.455`） | **`4.700 ms`**（min `4.368`） | **1.07×**（-6.2%） |
| `sum_loop.yx`（7 轮） | 200,000 次算术累加（`f64` vs 原生受检 `i64` `整`） | `52.820 ms` | **`46.184 ms`** | **1.14×**（-12.6%） |
| `container_throughput.yx`（7 轮） | 5,000 项 `列` 追加 + `典` 写入/哈希检索 + 遍历 | `45.170 ms` | **`39.363 ms`** | **1.15×**（-12.9%） |
| `factorial_loop.yx`（7 轮） | 4,000 × 递归 `阶乘(8)` 快槽与调用帧 | `13.184 ms` | `13.549 ms` | 0.97×（持平） |
| `v2_adt_match.yx`（7 轮） | **V2 专属**：20,000 次 ADT `枚` 穷尽 `匹`/`案` + 原生 64 位位运算 | — | **`32.667 ms`**（约 `1.63 µs/次`） | V2 新增原生能力 |

### 内建 VM 微基准（`yanxu 基准 30`）

| 指标 | `v1.5.0 LTS` | `2.0.0-beta.1` | 对比说明 |
| --- | ---: | ---: | --- |
| 解析耗时 | `0.220 ms` | `0.227 ms` | 持平（全功能现代语法解析器） |
| 字节码编译耗时 | `0.060 ms` | **`0.056 ms`** | **1.07×** |
| 字节码 VM（30 轮总计 / 单轮） | `21.792 ms`（`0.726 ms/轮`） | **`19.978 ms`**（**`0.666 ms/轮`**） | **1.09×**（较已退役 1.5 树解释器 `50.893 ms` 快 **2.55×**） |

---

## 三、验收结论

1. **吞吐与启动全面正向**：原生 64 位 `整(i64)` 算术与 `MapKey::Int(i64)` 直接哈希带来 **+14% ~ +15%** 的实测执行加速，冷启动与内建 VM 微基准均优于 `1.5.0 LTS`；
2. **零运行时膨胀**：`只读列<T>` 与 `可遍<T>` 静态协变视图及可变容器不变性完全在编译期完成，运行期零包装开销；`--no-default-features` 独立 `yanxu-runtime` 稳定控制在 **8.19 MiB**（较完整版瘦身 **37.7%**）；
3. **满足 V2.0 架构设计文档 §四 DoD #3 基准验收要求**。
