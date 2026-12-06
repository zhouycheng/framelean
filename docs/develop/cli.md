# FrameLean CLI

当前使用 HTTP 6 / FLL JSON 5。支持范围、分段规则、音频与图片参数见 [P2 媒体工具箱](toolbox.md)，视频体积与尺寸语义见 [目标体积说明](target-size.md)。

## 常用命令

```sh
framelean doctor
framelean --json analyze input.mp4 --wait
framelean --json options ANALYSIS_ID
framelean --json plan ANALYSIS_ID --format mp4
framelean compress input.mp4 --preset balanced --output out --wait
framelean compress ./素材 --recursive --target-size 5MB --output ./交付 --wait
framelean compress input.mov --target-size 20MB --max-height 720 --output out --wait
framelean convert input.mkv --format mp4 --output out --wait
framelean convert input.wav --format flac --output out --wait
framelean compress input.png --format webp --preset lossless --output out --wait
framelean split input.mp4 --duration 60 --output out --wait
framelean --json tasks --limit 50
framelean --json tasks --cursor NEXT_CURSOR
framelean --json task TASK_ID
framelean --json task TASK_ID --reconcile
framelean --json watch TASK_ID
framelean --json cancel --attempt-id ATTEMPT_ID
framelean --json cancel --analysis-id ANALYSIS_ID
framelean --json retry TASK_ID --wait
framelean queue list
framelean queue move TASK_ID --before ANCHOR_ID
framelean queue move TASK_ID --at 2
framelean queue reorder --revision REVISION TASK_C TASK_A TASK_B
framelean queue top TASK_ID
framelean queue pause
framelean queue resume
framelean queue status
framelean worker start
framelean worker status
framelean worker stop
```

独立 CLI 包包含 Worker、FLL 和媒体依赖，无需运行 Flutter。构建使用 `bash scripts/build/cli-macos.sh`；Windows 使用 `scripts/build/cli-windows.ps1 -FFmpegRoot SDK目录`，复制完整产物目录。Worker 自动启动。输出目录须已存在、可写并支持同卷硬链接；输出名称自动避让重名。

可用格式和预设由 FLL 返回。普通多文件压缩先尝试整批规划，部分文件无法生成方案时改为逐项规划，继续提交能处理的文件。`convert`、`split` 和通过分析 ID 提交的普通压缩需要共同方案。视频、音频和图片默认压缩为 MP4、M4A 和 WebP，转换需指定格式。软件视频编码三档为 CRF 18/23/28，默认 balanced，兼容 h264_crf23 别名。

## 视频压缩的元数据策略

新建视频压缩任务默认使用 `--metadata compatible`。它会保留画面方向、时间线和受支持的音频。若必须省略已识别的附加信息，例如 `mett`、`mebx` 定时数据轨、私有 SEI 或 Dolby Vision 动态元数据，方案会逐项列出源轨道编号、丢失内容和影响。兼容模式仍会拒绝无法安全处理的音视频轨、字幕和未知轨道。

需要完整保留时使用 `--metadata strict`。必须丢失元数据的文件会收到 `metadata_loss_required` 诊断并停止处理，其他文件仍可继续。受支持的 HDR 视频在兼容模式下默认保留 HDR 基础层。需要转换到 SDR 时显式指定 `--hdr sdr`。保留基础层时，成品可能无法再按 Dolby Vision 动态元数据调整每个场景的亮度。

```sh
framelean --json analyze phone.mov --wait
framelean --json options ANALYSIS_ID --metadata compatible
framelean --json plan ANALYSIS_ID --metadata strict
framelean --json compress phone.mov --target-size 2MB --output out --wait
framelean --json compress phone.mov --metadata strict --output out --wait
```

`options` 和 `plan` 的压缩操作接受同一选项。兼容和严格策略分别写作 `intent.preservation="compatible"` 和 `"preserve"`。已确认的方案、转换、分段和自动分段沿用各自的保留约束。脚本提交已审核方案时，按原样传入意图和方案摘要。

SDR 视频的预检会查看首帧。若编码时才发现方案中未列出的私有 SEI，两种策略都会停止该文件的处理并清理临时文件。硬件编码成品再次作为输入时，按新文件重新检查，兼容模式会提示即将省略的私有 SEI，严格模式会拒绝这类丢失。

### 查看每个文件的提示

- 预览时读取 `items[].input`、`options` 的 `items[].result.metadata_warnings` 或 `plan` 的 `items[].result.plans[].metadata_warnings`。空列表可省略。每项有 `code="metadata_loss"`、从 0 开始的 `track_index`、`item` 和说明影响的 `message`。
- 异步提交、执行和重试的回执提供 `metadata[]`，每项包含 `input`、`task_id`、`metadata_pending` 和 `metadata_warnings`。异步分析完成前，`metadata_pending=true` 表示仍在检查。原始提交回执按请求键重放，实时结果请用 `task` 或 `watch`。
- Worker 在编码前保存方案并更新版本号，存在丢失项时发出 `metadata_warnings` 事件。需要在决定是否提交前确认具体内容时，先运行 `analyze --wait` 和 `options`。直接异步提交后，终端先提示查看任务，`watch` 和 `--wait` 将已知的逐文件警告写入 stderr。
- 查询当前任务时读取顶层 `metadata_pending` 和 `metadata_warnings`。历史列表读取 `items[]` 上的同名字段，等待结果读取 `tasks[]`。成品的编码报告保留实际警告。失败项应同时检查 `current_error`，严格模式的拒绝原因在规划诊断中。

## 桌面端与脚本调用

需要立即拿到任务 ID 时，用 `compress --async` 将分析和压缩一起追加到队尾。队列暂停时也能提交。对明确列出的文件，Worker 按输入顺序在同一事务里为每项创建一个分析、一个任务和一次执行。目录先在本地扫描、去重和排序，扫描问题见 `failures` 和 `skipped`。普通 `compress` 仍先等分析和规划完成。需要调整位置时用 `--next`、`--before` 或 `--preempt` 代替 `--async`。

```sh
mkdir -p out
framelean --json --request-id import-42 compress --async a.mov b.mp4 --target-size 2MB --output out
framelean --json task TASK_ID
framelean --json watch TASK_ID_A TASK_ID_B
framelean --json analyses --limit 50
framelean --json analysis ANALYSIS_ID
```

提交成功后，回执中的 ID 按输入顺序对应。以下节选省略逐文件元数据状态。

```json
{"accepted":true,"request_id":"import-42:compress/submit","analysis_ids":["A1","A2"],"task_ids":["T1","T2"],"attempt_ids":["E1","E2"]}
```

保存 `task_ids` 用于重连。相同请求键和相同提交内容返回原回执，即使队列已执行完毕。改变文件顺序、输出目录或压缩参数再用同一键，返回 `request_conflict`。CLI 将写入操作名追加到键后，同一键对应的 `analyze` 和 `execute` 分别去重。每次新的业务操作使用新键。键长为 1–90 个 UTF-8 字节，Worker 的请求体上限为 64 KiB，包含追加的请求 ID。

| `task TASK_ID` 字段 | 使用方式 |
| --- | --- |
| `task.id`、`task.input` | 任务 ID 和源文件路径 |
| `latest_attempt.id`、`latest_attempt.status` | 当前执行。等待中的状态为 `queued`、`running`、`validating`、`publishing`。观察到 `reconciling` 时需核对发布状态 |
| `phase`、`progress` | 当前阶段和阶段进度。进度为 0–1 或 `null`，可随 `pass1`、`pass2`、`size_correction` 切换重新计数。缺少事件时阶段取当前执行状态。以执行状态判定完成 |
| `execution_paused`、`execution_preempted` | 当前执行暂停、为急件让位 |
| `current_error` | 当前执行的 `error_json`，无错误时为 `null`。优先读取 `code`、`message`，规划诊断见 `details.diagnostics` |
| `encoding_report` | 当前执行校验记录中 `rule=encoding_report` 的 `actual`，尚无记录时为 `null` |
| `outputs` | 仅在当前执行成功时使用 `attempt_id == latest_attempt.id` 且 `status == succeeded` 的 `final_path`、`size_bytes`。历史页可用 `next_cursor` 继续查询 |

取消时传 `cancel --attempt-id E1`。失败、取消或中断后用 `retry T1`，任务 ID 保持不变，执行 ID 更新。若原任务尚未生成方案，重试也会分配新的分析 ID。重新连接后可用 `queue status` 查看暂停状态，用 `queue resume` 继续。查询失败任务本身成功时退出码为 0，`watch` 和 `--wait` 按终态返回退出码。混合批次中失败优先于取消。命令错误返回 `{"error":{"code":"…","stage":"…","message":"…","retryable":false,"details":null}}`。调用方应先检查退出码并保留每项结果。

### 中断、空间不足和重试

Worker 在正式文件发布前意外退出时，重启后会核对临时文件和发布记录。确认未发布的执行显示为 `interrupted`，已经持久记录的取消请求显示为 `canceled`。若状态为 `reconciling`，先恢复输出目录访问并完成核对，避免重复发布。

`current_error.retryable=true` 表示可以在解决原因后重试。Worker 发现工作卷或输出卷空间不足，或写盘时收到系统的空间耗尽错误时，会返回 `disk_space`。释放空间后，先用原任务 ID 确认状态，再为本次重试指定新的请求键。重试请求失去响应时，沿用这个键获取原回执。

```sh
framelean --json task TASK_ID
framelean --json --request-id retry-42 retry TASK_ID
framelean --json queue status
framelean --json queue resume
framelean --json watch TASK_ID
```

仅在确认要继续整个暂停队列时运行 `queue resume`。任务进程仍在时，`pause TASK_ID` 和 `resume TASK_ID` 可暂停和继续受支持的软件编码。Worker 意外退出后，重试从头执行，沿用任务 ID 并分配新的执行 ID。若源文件或原方案已变化，需要重新分析并确认方案。

### 提交已确认的方案

`framelean --json --request-id export-42 execute --stdin < reviewed.json` 从标准输入读取一个对象。把 `plan` 回执中每项的 `analysis_id` 和 `result` 下的 `intent`、`selection`、`plan_set_digest` 按下面的结构传入。示例中的 ID 和摘要需要替换为实际值。

```json
{
  "output_directory": "out",
  "items": [{
    "analysis_id": "A1",
    "intent": {"operation": "compress", "preservation": "compatible"},
    "selection": {"container": "mp4", "preset": "balanced"},
    "expected_plan_set_digest": "PLAN_SET_DIGEST"
  }]
}
```

Worker 重新核对源文件和方案摘要。若返回 `batch_invalid`，检查 `error.details.items`，按需重新分析或确认方案。单次展开后最多 100 个任务。成功后 `outputs` 记录分析、分段和任务的对应关系，成品路径由任务查询提供。

### 视频压缩与分段建议

`options`、`plan` 的压缩操作和 `compress` 支持 `--hdr sdr|preserve` 和 `--encoder software|auto|videotoolbox`。默认使用软件编码。显式指定 VideoToolbox 时要求硬件编码成功，`auto` 可回退到软件。通过 `encoding_report.encoder`、`hardware_accelerated`、`fallback_reason` 核对实际路径。使用 `--hdr preserve` 显式选择 HDR 基础层。实际色彩和元数据处理见方案的 `effects` 和回执的 `encoding_report.hdr`。

```sh
framelean --json analyze input.mp4 --advice --wait
framelean --json analyze input.mp4 --advice --ai --wait
framelean --json --request-id segments-42 analyze input.mp4 --advice --auto --output out --wait
```

`--advice` 仅提供建议，`--ai` 另启用本机识别。读取 `items[].media_json.advice` 中的 `ranges` 和 `preset`。显式添加 `--auto --output DIR` 时只接受一个输入，CLI 等分析完成，用同一分析 ID 按建议区间和预设提交 MP4 精确分段。每段可以单独重试。省略 `--wait` 时在分段入队后返回。若在入队前退出 CLI，可用原请求键和原参数重新调用。

## 多文件和整目录压缩

`compress` 接受已有目录，默认扫描当前层的 MP4、MOV 和 MKV，扩展名大小写均可。`--recursive` 包含子目录。扫描跳过链接、其他类型的文件和位于素材目录内的输出目录。输出目录可以是素材的子目录，须提前创建，并与输入目录使用不同路径。

`--target-size 5MB` 将每个成功输出限制在 5,000,000 字节以内。也可以一次传入多个文件路径，例如 `framelean compress 手机.mp4 竖屏.mov 录屏.mov --target-size 5MB --output out --wait`。遇到无法保留的旋转标记、HDR、损坏文件或过小的预算时，CLI 列出对应路径和原因，其余文件继续处理。所有成品写入指定输出目录，重名自动避让。

普通批量命令默认返回任务 ID 和准备阶段的失败项。加 `--wait` 后，终端列出成功成品的路径和字节数，并汇总成功、跳过和失败数量。混合批次出现失败时返回退出码 4，成功文件仍可打开。如果未完成项全部由用户取消，退出码为 5。

调用方可使用 `--json` 读取 `task_ids`、`skipped`、`failures` 和 `summary`。`--wait` 还返回 `tasks`。从当前成功尝试的 `outputs[].final_path` 和 `size_bytes` 读取成品，从 `failures[].input` 和 `reason` 读取提示。规划失败时，`error.details.items[].result.diagnostics[]` 提供稳定的原因码，例如 `orientation_unavailable` 和 `hdr_unavailable`。终端进度写入 stderr，stdout 中只有 JSON 结果。[macOS 实拍与录屏验收](macos-cli-real-media-validation.md)

界面可以先保存异步提交返回的 `task_ids`，再用 `framelean --json queue status` 读取 `active.event` 中的阶段 `phase`、阶段内进度 `progress` 和已处理媒体时间 `processed_time_us`。双遍编码从 `pass1` 进入 `pass2` 时，媒体时间重新从零开始。用 `framelean --json task TASK_ID` 查询单项结果时，从 `outputs` 中选择 `attempt_id == latest_attempt.id` 且 `status == "succeeded"` 的成品。

批量报告的 `summary.submitted` 是已创建的任务数。`summary.failed` 同时计入准备阶段和执行阶段的失败，已入队后失败的文件也计入 `submitted`。例如，两个成功文件、一个坏文件头和一个在解码中失败的文件，可以得到 `submitted=3`、`succeeded=2`、`failed=2`。[macOS 长片与 300 项连续批量验收](macos-cli-endurance-validation.md)

## 提交压缩急件

```sh
framelean compress urgent.mp4 --next --target-size 5MB --output out --wait
framelean compress urgent.mp4 --before TASK_ID --output out
framelean compress urgent.mp4 --preempt --target-size 5MB --output out --wait
```

`--next` 将本批放到所有等待工作之前；`--before TASK_ID` 插到指定的等待执行任务之前。CLI 在提交时返回任务 ID。Worker 轮到该任务时依次分析、规划和压缩，当前工作先执行完毕。多文件按输入顺序入队，递归目录按扫描得到的路径排序。同一参照任务前连续提交的批次依提交顺序执行。参照任务已经开始、取消或结束时，整次提交会被拒绝。

macOS 上，`--preempt` 将急件放到队首。如果当前任务正在用 libx264 编码，Worker 等编码器确认暂停后，再开始分析和处理急件。急件成功、失败或取消后，原任务在同一 Host 中从暂停点继续，其余等待任务保持原顺序。原任务若已手动暂停，急件结束后仍需用 `resume` 继续。Worker 同时保留一个被抢占的编码上下文，退出 Worker 会结束这次执行。用 `watch TASK_ID` 可以查看让位状态，脚本可读取 `task` 的 `execution_preempted` 字段。

暂停队列也能接收急件，恢复后按保存的位置执行。损坏文件或不可达的体积预算会计入任务失败，后续任务继续执行。`--wait` 会等待终态，有失败项时返回退出码 4。

## 调整等待队列

`queue list` 按实际执行顺序列出等待任务的位置、任务 ID、源路径和队列版本。移动命令使用任务 ID。一个任务开始执行后，可以继续调整后面的任务。

| 操作 | 命令 |
| --- | --- |
| 插到另一个任务前面或后面 | `queue move B --before A` 或 `queue move B --after A` |
| 上移或下移一位 | `queue move B --up` 或 `queue move B --down` |
| 移到等待任务的首位或末位 | `queue move B --first` 或 `queue move B --last` |
| 移到第 N 位（从 1 开始） | `queue move B --at N` |
| 优先于所有等待工作，包括待分析素材 | `queue top B` |
| 一次指定整个等待队列 | `queue reorder --revision R C A B` |

整队重排须使用最近一次 `queue list` 显示的版本，完整列出每个等待任务一次。任务入队、开始、取消或顺序改变后，旧版本会被拒绝，重新查看再调整。`move` 和 `top` 也可带 `--revision R`。省略时，Worker 按命令执行时的队列定位。参照任务须仍在等待；位置越界、ID 重复或遗漏时，整次修改失败。首位继续上移、末位继续下移均保持原位。

普通重排在已有执行位置之间调整顺序，穿插的分析保留调度位置。普通提交和重试的任务排在队尾。顺序写入 SQLite，Worker 重启后可用 `queue list` 核对，再用 `queue resume` 继续。

## 暂停和继续当前编码（macOS）

`framelean pause TASK_ID` 暂停正在用 libx264 压缩的任务，适用于画质预设和目标体积模式。`framelean resume TASK_ID` 让同一次执行从暂停点继续。两条命令都返回执行 ID 和编码器确认的状态。用 `framelean watch TASK_ID` 可以看到暂停提示，`framelean --json task TASK_ID` 的 `execution_paused` 字段可供脚本读取。

暂停期间保留编码上下文、临时文件和当前执行位置，后续任务继续等待。需要放弃当前执行时，使用 `framelean cancel --attempt-id ATTEMPT_ID`。取消后 Worker 清理该次临时输出和工作目录，后续任务按队列顺序执行。单独设置的 `queue pause` 仍然有效。

执行暂停适用于正在编码的阶段。分析、输出校验或发布阶段会返回状态提示。暂停点随当前 Worker 和 Host 的生命周期保留；进程意外退出后按中断恢复规则处理。

## 后台与结果

默认在入队后返回任务 ID，`--wait` 等待各项终态。退出 watch 或 Ctrl-C 只结束观察；准备阶段已提交的分析继续，尚未创建的处理任务不自动提交。等待中的处理任务可用 queue top TASK_ID 置顶，最后置顶的任务优先执行，其余任务保持相对顺序。Worker 重启后保留顺序，队列暂停，使用 queue resume 继续。观察连接断开时返回连接错误，重新 watch 可查询恢复结果。

`--json` 的 stdout 仅输出一个 JSON 结果，准备与进度写 stderr。`--request-id` 为写操作提供去重键，重复键必须对应相同参数。分段一次返回多个任务，成功结果独立保留。

| 退出码 | 含义 |
| --- | --- |
| 0 | 接受或查询成功，或等待到成功 |
| 2 | 参数、候选、方案或请求冲突 |
| 3 | Worker/组件不可用或协议不匹配 |
| 4 | 等待到失败、中断或待核对 |
| 5 | 等待到取消 |

异步退出码 0 仅表示请求已接受。文本模式下，队列和批量压缩使用摘要，其余命令显示格式化 JSON。

## 数据与诊断

数据目录仍为应用支持目录中的 `FrameLean/data-v2`，运行连接在 `FrameLean/runtime`。macOS 基目录为 `$HOME/Library/Application Support`，Windows 为 `%LOCALAPPDATA%`。运行目录应在正式退出 Worker 后处理；数据库与迁移备份保留。

开发验证可设置 FRAMELEAN_RUNTIME_DIR、FRAMELEAN_DATA_DIR、FRAMELEAN_ENGINE、FRAMELEAN_FLL。独立包无需这些覆盖。doctor 返回版本与恢复状态；日志为运行目录中的 worker.log 和 logs/host.log，endpoint.json 中的私有令牌不进入报告或仓库。

升级需同步 CLI、Worker、FLL 与 Flutter。旧 Worker 通过对应旧客户端正式退出；新版不自动强制替换。SQLite 当前为版本 6，从版本 5 升级时保留已有等待顺序、历史和发布记录。
