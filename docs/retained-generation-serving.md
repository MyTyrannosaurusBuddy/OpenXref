# 显式只读服务 retained generation（#34 切片）

本次只做单实例生命周期内的显式启动选择：在已有 `xref serve` 上增加
`--snapshot <generation>`，指定一个已保留的 generation 只读加载；不修改
`CURRENT`，不静默回退到最新代，不做动态 registry/热切换、Web UI、GC、自动删除
或多仓库版本选项。

## 使用

```bash
# 默认（不指定）仍加载 CURRENT
xref serve -i /path/to/index -r /path/to/source -p 7891

# 显式只读加载一个 retained generation；缺失/不可用/不兼容直接退出非零
xref serve -i /path/to/index --snapshot gen-1797418198581 -p 7892
```

- 不指定 `--snapshot`：行为不变，读取 `CURRENT` 指向的 generation。
- 指定 `--snapshot GEN`：只打开 `generations/GEN/manifest.json` 及其
  segment/content pack/SQLite，不读取也不写 `CURRENT`；若省略 `-r`，root 从
  该 generation 的 manifest 解析。
- 明确失败（不会回退到 CURRENT/最新代）：
  - generation id 不是单一安全路径组件（含 `/`、`\`、`..`、`:` 等）→ 拒绝；
  - `generations/GEN/manifest.json` 不存在 → `requested generation 'GEN' is
    not available`；
  - manifest 的 `generation` 与请求不一致 → `manifest mismatch`；
  - manifest `format` 与当前 binary 的 `INDEX_FORMAT`（当前 21）不一致 →
    `incompatible index format`；
  - segment/content pack/SQLite 损坏或引用缺失 → 沿用加载期校验错误；
  - 上述错误都发生在绑定/服务前，进程非零退出。
- 加载成功后，`snapshot_id`/`/api/v1/health.snapshot_id`/
  `/api/v1/stats.generation`/`/api/v1/workspace.generation` 均为所选
  generation；`snapshot_id` pin 与 `409 snapshot_mismatch` 语义保持不变。
- `/api/v1/snapshots` 仍只读枚举目录：`loaded_generation` 是当前进程实际打开
  的代，`current_generation` 来自磁盘 CURRENT；`loaded` 与 `current` 可能不同。
- 多个有界本地实例可在不同端口分别服务显式 A 与默认 B（或显式 B），互不共享
  进程状态；两者都不会修改 CURRENT。

## A/B 真实测试覆盖

`crates/xref-server/tests/retained_generation.rs`：

1. Git fixture 建 A（a.c=`alpha_a`、b.c=`shared_b`）→ 修改 a.c 提交 B → 增量
   索引 B。检查 B 的 manifest `content.packs` 同时引用 A 的 pack 与 B 的 pack。
2. 显式 A 实例与默认 B 实例共存：
   - `/api/v1/file?path=a.c` 分别返回 `alpha_a` / `beta_a`；
   - 只存在于 A pack、由 B 引用的 `b.c` 两个实例都可读；
   - 同一点位 `/api/v1/xref?path=a.c&line=1&character=25` 在 A/B 分别解析到
     `alpha_a` / `beta_a`；
   - `/api/v1/workspace` 分别返回各自 immutable provenance commit A / B；
   - 错误 pin 在两个实例上都返回 typed `409 snapshot_mismatch`；
   - `/api/v1/health` 与 `/api/v1/snapshots` 报告所选 loaded/current 身份；
   - 全程 `CURRENT` 字节未变化。
3. 负例：缺失 generation、路径遍历 id、manifest format=999、manifest
   generation mismatch 均显式失败；不触碰 CURRENT，之后显式 A 仍可加载。

## 限制与未验证

- 这是每进程启动选择，不是动态多版本 registry；切换版本需启动新实例或重启
  （已有 pin/409 与 loaded snapshot 语义不返工）。
- 未实现 retention/GC dry-run、自动清理、依赖图/rollback 管理命令；不会删除
  任何 generation 或仍被引用的 pack。
- 未实现 URL 版本路由、Web UI 版本切换、多仓/revision 过滤。
- 本切片不改变磁盘 format（仍 21）或 generation manifest schema；旧
  generation 只要格式兼容即可被显式加载。
