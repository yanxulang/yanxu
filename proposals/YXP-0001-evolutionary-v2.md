# YXP-0001：言序 V2.0 演进式架构收口与现代语言升级

- **状态**：接受（阶段实施中：`M7 → M8 → M9`）
- **生效分支**：`main`（`2.0.0-alpha.1` 起）；`1.x` 长期维护分支 `release/1.5-lts` 保持严格 1.x 向后兼容
- **关联规格**：[`docs/design/v2-evolution-architecture.md`](../docs/design/v2-evolution-architecture.md)
- **创建日期**：2026-12-27

---

## 一、摘要

本提案定义言序语言从 `1.5.0 LTS` 演进至 `2.0.0` 的整体技术方案：**严禁推倒重写**，在完整保留 ~85% 已验证核心引擎（字节码编译器、循环 GC 字节码 VM、协作纤程调度、紧凑 YXB、保注释格式化器、LSP/DAP、ABI v2 + `yanxu-native-sdk`、完整 WASM/JSON 桥与 `yanxu-package` 供应链核心）的前提下，分三阶段完成：

1. **M7（架构减负与极限瘦身，`2.0.0-alpha.1`）**：移除 ~7,450 行树遍历解释器 `src/interpreter.rs` 与 ~1,400 行历史 ABI v1 `src/native_abi.rs`；以 `#[non_exhaustive]` 解锁 AST 与公开错误枚举，将具名导入升级为一等 `StmtKind::ImportMembers`（彻底消除控制字符走私编码）；将 16,820 行 `crates/yanxu-package/src/package.rs` 拆分为 10 个核心子模块与 4 个测试子模块（单文件均 ≤ 1,917 行），并通过 Cargo features 剥离开发期依赖以精简 `yanxu-runtime` 独立运行时（实测 8.03 MiB，较完整工具链缩减 35.1%）。
2. **M8（现代语言、原生 64 位整数与类型系统健全，`2.0.0-alpha.2 → beta.1`）**：引入 `跳出`/`继续`、`否则 若`、`终了`（finally）、`%` 与位运算符/复合赋值、`匹`/`案` 模式匹配、`枚`（ADT）、Lambda、`插「...」` 字符串插值、默认/变长参数、解构赋值、用户自定义泛型、原生 `整`（`i64`）与 `浮`（`f64`）双轨数值模型、可变容器不变性与空字面量双向推断，并配套 `yanxu 迁移` 自动迁移工具。
3. **M9（生态回迁与插件现代化，`2.0.0-rc.1 → 2.0.0`）**：全生态 24 个官方库通过 `2.0` 回归，`vscode-extension 2.0` 完成 TypeScript 迁移并移除冗余正则索引器收敛至 `yanxu lsp`。

---

## 二、动机

截至 `1.5.0 LTS`，言序底层工程质量与运行时能力已臻成熟，但存在四项只有主版本演进才能根治的结构性制约：

1. **双引擎维护债**：每增加一条语句或标准库能力，均需同时在 `src/vm.rs` 与 7,449 行历史树遍历解释器 `src/interpreter.rs` 中重复实现并维护双轨一致性测试。
2. **历史原生 ABI v1 负担**：`src/native_abi.rs`（1,403 行 JSON 字符串桥接）已被零依赖强类型 `ABI v2` + `crates/yanxu-native-sdk` 全面超越。
3. **公开 Rust AST 枚举 SemVer 锁死**：1.x 公开暴露了非 `#[non_exhaustive]` 的 `ast::{StmtKind, ExprKind, TypeKind, Literal}`，导致 1.2 具名导入被迫用 `\u{0000}`/`\u{001e}`/`\u{001f}` 塞入 `Import.alias`，且阻止新增高频现代语法。
4. **单文件与运行时耦合过重**：`crates/yanxu-package/src/package.rs` 达 16,760 行，`yanxu-runtime` 静态链接了打包/图片/PE/REPL 等开发期依赖导致独立二进制偏大。

---

## 三、用户示例

### M7（架构透明，既有 `.yx` 源码零改动运行）

```yanxu
公 引「工具.yx」取 格式化，校验；

定 列表：列<数> 为 【1，2，3】；
言 长度（列表）；
```

### M8（现代语法与原生 64 位整数预览）

```yanxu
公 枚 查找结果<甲> 则
    找到（值：甲），
    未找到
终

公 法 首个偶数（数值列：列<整>）：查找结果<整> 则
    逐 项 于 数值列 则
        若 项 % 2 不等于 0 则
            继续；
        终
        归 查找结果.找到（项）；
    终
    归 查找结果.未找到；
终
```

---

## 四、词法 / 文法

- **M7**：保持既有 `.yx` 1.5 文法 100% 不变；仅升级内部 AST 表示，将 `[公] 引「路径」取 成员...；` 映射为一等 `StmtKind::ImportMembers { path, members }`，彻底移除 `IMPORT_MEMBERS_PREFIX` 控制字符编码；全部公开 AST 枚举标注 `#[non_exhaustive]`。
- **M8**（独立细化至后续 YXP-0002/0003）：新增关键字 `跳出`、`继续`、`终了`、`匹`、`案`、`枚`；收严 `is_identifier_char` 禁止吞并 ASCII 位/取模运算符；新增 `插「...」` 显式插值字面量与 `0x`/`0b`/`0o`/`_` 数字字面量。

---

## 五、静态类型

- **M7**：保持 1.5 全部静态类型规则与 28 个标准库模块签名不变。
- **M8**：
  - 引入原生 `整`（`i64`）与 `浮`（`f64`），`数` 作为 `整 | 浮` 兼容联合别名；
  - 收紧可变 `列<T>`/`典<K, V>` 不变性，新增只读协变视图；
  - 实现空字面量 `【】`/`{}` 根据目标标注的双向类型推断，并要求裸 `列`/`典` 显式参数化或由初始化推断；
  - 复用 1.2 类型变量求解器开放用户自定义泛型类与泛型函数。

---

## 六、运行语义

- **唯一执行引擎**：自 `2.0.0-alpha.1` 起，字节码编译器 + 寄存器/局部槽字节码虚拟机（`Vm`）成为唯一执行引擎；`yanxu::run`、`yanxu::run_file`、`yanxu 查/行/试/调/基准/兼容`、`embed::Engine`、REPL 与 DAP 全部直连单 VM。
- **唯一原生扩展协议**：自 `2.0.0-alpha.1` 起，仅支持 `ABI v2`（入口符号 `yanxu_native_module_v2`）与 `crates/yanxu-native-sdk`。

---

## 七、错误行为

- 移除 `--engine interpreter`、`YANXU_ENGINE=interpreter` 与 DAP `runtime = "interpreter"`，显式传入时返回清晰迁移错误提示指向 `1.5.x LTS` 或移除该参数。
- 尝试加载仅提供 `ABI v1` 的历史动态库时返回明确版本错误提示，引导使用 `yanxu-native-sdk` 升级至 `ABI v2`。
- M8 中原生 `整` 算术默认检查溢出，抛出稳定错误码 `INT_OVERFLOW`。

---

## 八、权限与资源预算

- 严格保持言序零默认权限沙箱（`文件`/`网络`/`本地网络`/`TCP监听`/`UDP绑定`/`环境`/`进程`/`原生扩展`/GUI 能力集）与单调递增 `Budget`（步数、栈深度、内存与时间预算）不变。
- 单 VM 消除双引擎后，所有资源计费与沙箱检查仅有一处权威路径，降低绕过面。

---

## 九、树解释器 / VM 实现

- **树解释器**：在 M7（`2.0.0-alpha.1`）正式移除 `src/interpreter.rs`；共享调试契约（`DebugHook`、`DebugSnapshot`、`DebugFrame`、`DebugVariable`）下沉至 `src/debugger.rs` 与 `src/vm.rs`。
- **VM**：完整保留 1.4/1.5 既有循环引用 GC、零拷贝字符串切片、紧凑 YXB、协作纤程调度与原生 TLS/流式 I/O；后续 M8 新语法与原生 `整(i64)` 直接在字节码编译器与 VM 指令集中实现。

---

## 十、格式化 / LSP / Tree-sitter / VS Code / 文档影响

- **M7**：格式化器、LSP、DAP、文档生成器无缝适配 `StmtKind::ImportMembers`；Tree-sitter 语法无需破坏性修改；`tests/semver_surface.rs` 随主版本升级进入 2.0 门禁基线。
- **M8**：每新增一条语法必须同步更新格式化器、LSP、DAP、Tree-sitter 语法与差分语料、`yanxu 迁移` 及 `docs.yanxu.dev`。
- **M9**：`vscode-extension v2.0.0` 完成 TypeScript 重构并收敛符号索引至 `yanxu lsp`。

---

## 十一、兼容性

- **`1.5.x LTS`（`release/1.5-lts`）**：永久保持 1.x 向后兼容，继续接收安全与关键缺陷修复；预发布标签 `v2.0.0-alpha.*` / `beta.*` / `rc.*` **严禁覆盖 `v1.5.x` 的 `Latest` 指向**。
- **2.0 源码兼容**：绝大多数 1.5 `.yx` 源码无需改动即可运行；M8 引入的少数类型严格化变更须由 `yanxu 迁移` 自动改写。

---

## 十二、弃用或迁移

- 移除项（2.0.0-alpha.1）：`src/interpreter.rs`、`--engine interpreter`、`YANXU_ENGINE`、`embed::Backend::Tree`、`src/native_abi.rs`（ABI v1）与 `examples/native-extension-rust`。
- 迁移路径：
  - 普通 `.yx` 项目：删除脚本中遗留的 `--engine interpreter` / `YANXU_ENGINE` 参数即可；
  - Rust 宿主嵌入方：使用 `yanxu::embed::Engine`（默认 VM）；
  - 原生扩展作者：使用 `crates/yanxu-native-sdk` 的 `yanxu_native_module!` 宏输出 `ABI v2`；
  - M8 语法/类型升级：运行 `yanxu 迁移 --from 1.5 --to 2.0`。

---

## 十三、测试计划

- M7 合并前全量回归：
  - 原 `tests/language.rs`、`tests/multi_file_oop.rs`、`tests/v15_async_tls_streaming_and_stdlib.rs`、`tests/cli_runtime_and_stdlib.rs`、`tests/vm_memory_safety_and_gc.rs`、`tests/native_extension.rs`（ABI v2）、`tests/ide_dap_test_repl_upgrades.rs` 全部面向单 VM 通过；
  - 全平台 CI（Linux/macOS/Windows × x86_64/ARM64 + WASI + ASAN + UBSAN + Miri + 8 项 Fuzzing + CodeQL + 覆盖率 ≥ 75%）全绿；
  - M7 C4 瘦身完成后记录 Linux x64 独立运行时二进制体积回归基准：启用 `--no-default-features` 剥离工具链与打包依赖后，完整保留 28 个标准库（含 TLS 1.3 / HTTP / 正则 / Gzip·Tar / Native ABI v2）的 `yanxu-runtime` 实测为 **8.03 MiB（8,424,080 字节）**，较完整 `yanxu`（12.37 MiB / 12,974,552 字节）缩减 **35.1%**；后续可在 M8/M9 按需拆出可选网络/正则子特性以服务 ≤ 3.5 MiB 的极简嵌入式/纯计算场景。

---

## 十四、安全考量

- 删除 ~8,800 行双引擎与 ABI v1 历史代码直接收缩了攻击面与 `unsafe` FFI 表面积；
- ABI v2 统一具备有界深拷贝/借用检查、句柄代际隔离与宿主事件泵隔离，结合 `yanxu-native-sdk` 彻底消除手写裸指针胶水；
- 独立运行时裁剪后不含开发期打包/PE/图片解析依赖，进一步减少终端部署二进制的第三方依赖暴露面。

---

## 十五、替代方案

1. **继续在 1.x 内绕过 SemVer 硬塞新特性**：已被实践证明导致控制字符走私编码、双引擎维护成本翻倍与 512 字节查表等扭曲实现，否决。
2. **完全推倒另起新仓库重写 V2**：将浪费已验证的循环 GC、纤程调度、保注释格式化器、LSP/DAP、ABI v2、WASM 桥与六平台供应链基础设施（重写需数倍周期且重引入历史安全缺陷），否决。

---

## 十六、未决问题

1. **M8 字符串插值定界符**（将在 `YXP-0002` 最终定稿）：推荐采用显式前缀 `插「共 {数量} 项」` 以对既有含 `{}` 的 JSON/言标模板字面量保持 100% 零破坏。
2. **`yanxu-vm` 独立 crate 公开 API 最小化范围**（将在 M7 C4 实施时按实测依赖树定稿）。
