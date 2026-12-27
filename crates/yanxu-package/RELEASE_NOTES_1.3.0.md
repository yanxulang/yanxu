# yanxu-package 1.3.0

## 摘要

- 与言序 `1.3.0` 同步发布次版本：
  - `PermissionSet` 新增正交 CLI 文件权限能力 `allow_all_files()` / `all_files_allowed()`（对应清单 `[权限] 文件 = ["*"]` / `["任意"]`），在 `intersect()` 权限收窄中严格保持最小权限原则，不影响网络、进程、环境与原生扩展隔离；
  - `BuildConfig` 新增可选步数预算 `max_steps()` / `with_max_steps()`（对应清单 `[构建] 最大步数 = 0 | "无限" | <正整数>`）。
- 包清单格式 2、锁文件格式 2 与既有公开 Rust 结构体字段保持 100% 向后兼容。
