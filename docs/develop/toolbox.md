# P2 媒体工具箱

当前版本：HTTP 6、FLL JSON 5、MediaFacts 4、ExecutionPlan 4、C ABI 1、SQLite 6。桌面端和 CLI 均可发起压缩、格式转换与视频分段。桌面端选择「格式转换」或「视频分段」后添加媒体；已导入的视频可点「分析分段边界」。选择可用输出格式，核对方案预览后提交。每个片段独立进入队列。

## 支持范围

| 类型 | 输入 | 输出与处理 |
| --- | --- | --- |
| 视频 | MP4/MOV/MKV，单 H.264/HEVC 视频和可选单 AAC | 三档压缩、转换、严格目标体积及高度控制、规则分段。压缩支持受控旋转与 HDR 输入，具体约束见 [CLI 的视频选项](cli.md#视频压缩与分段建议) |
| 音频 | 单音轨、单/双声道 WAV/FLAC（16/24-bit）、MP3、AAC/M4A | WAV、FLAC、MP3、M4A；采样率和布局需能由目标编码器保留 |
| 图片 | 静态 8-bit JPEG/PNG/WebP，灰度或 RGB，可带透明像素 | JPEG、PNG、WebP；保留有效像素方向、EXIF 和 RGB ICC |

压缩默认输出分别为 MP4、M4A、WebP。`convert` 必须指定格式。转换、分段和按分析 ID 提交的压缩要求批次内有共同方案，单次方案提交最多展开 100 个输出。通过文件路径批量压缩时，共同方案不可用会逐项规划，继续提交可处理的文件。

音频有损三档：quality / balanced / small，双声道为 256/192/128 kbps，单声道为 128/96/64 kbps。WAV/FLAC 使用 lossless；无损来源保留 16/24-bit 位深，有损来源解码后使用 24-bit PCM。这里的压缩指编码体积取舍，不做动态范围压缩。已有标签须能映射到目标容器；封面、多音轨、复杂布局和未适配标签会得到诊断。

JPEG 三档使用 qscale 2/4/8；WebP 三档质量值为 90/80/65，另提供 lossless。PNG 使用无损编码。无损输出会比较解码像素；有透明像素时还会检查完整 alpha 通道。透明图片没有 JPEG 候选。原始 EXIF（包括方向）及 ICC 通过 img-parts 保留；XMP、未适配 PNG 附加块、非 RGB ICC、特殊 JFIF 密度等目前会阻止生成候选，避免静默丢失信息。文件上限 64 MiB，单边 32768、总像素 6400 万；WebP 输出单边另受 16383 限制。动画和 16-bit 图片给出不支持诊断。

## CLI

```sh
framelean convert input.wav --format flac --output out --wait
framelean compress input.flac --preset quality --output out --wait
framelean convert input.aac --format m4a --output out --wait
framelean compress photo.png --format webp --preset lossless --output out --wait
framelean convert photo.jpg --format png --output out --wait
framelean split input.mp4 --duration 60 --output out --wait
framelean split input.mp4 --range 10.25:30 --range 45:60 --output out --wait
framelean split input.mkv --chapters --output out --wait
framelean split input.mp4 --duration 60 --mode fast --output out --wait
framelean analyze input.mp4 --profile split --wait
framelean plan ANALYSIS_ID --operation split --duration 60 --format mp4
```

输出目录先创建。时间使用最多六位小数的非负秒数，内部保存整数微秒；区间为 `[开始, 结束)`。`--duration`、`--range`、`--chapters` 互斥。按时长切分会保留末尾短段。章节标题和来源范围记录在每段的不可变方案中，输出片段不再携带原文件的全局章节表。

默认 accurate：保留区间内的视频帧时间戳，按采样裁切并重新编码 AAC；视频边界遵循帧粒度。FLL 会定位到前方解码起点，保留音频预热区间；粗音频时间基从头累计采样，防止毫秒舍入产生漂移。fast 仅支持已扫描确认 IDR 边界的 H.264：请求边界吸附到最近的独立关键帧，等距取较早者，文件末尾保持末尾。计划同时显示请求范围和实际范围；对齐后空段会提前拒绝。HEVC 使用 accurate。

每段独立进入现有队列，命名为 `原名-seg-001.ext`，重名增加编号。成功段立即发布，取消或失败段可单独重试；重试保留原参数。退出终端或观察不会取消后台任务。`--target-size` 与 `--max-height` 继续用于整视频压缩，分段使用格式和质量预设。

## 方案与提交

分析档位为 basic、size_budget、split。split 扫描在 Worker 的重任务槽位中运行，支持进度和取消；关键帧索引上限 200000 项。短查询只读已保存事实。缓存仍按来源指纹、事实版本和分析档位匹配。

`POST /v6/plan` 的逐输入结果为：

```json
{"intent":{"operation":"split","preservation":"preserve","split":{"rule":"duration","duration_us":60000000,"mode":"accurate"}},"selection":{"preset":"balanced","container":"mp4"},"plans":[{"segment":{"index":1,"requested":{"start_us":0,"end_us":60000000},"actual":{"start_us":0,"end_us":60000000},"title":null},"plan_digest":"每段摘要"}],"plan_set_digest":"整组摘要"}
```

示例省略了计划中的媒体、来源、实际参数、资源和校验字段。普通压缩或转换的 plans 长度为 1。客户端向 `/v6/execute` 提交原 intent、selection 和 `expected_plan_set_digest`；Worker 通过 FLL 重算并核验整组方案，再在一次事务里展开独立任务。响应包含 task_ids、attempt_ids，以及 outputs 中的 analysis_id / segment / task_id 对应关系。Worker 不接受客户端自定义的可信执行参数。CLI 对短查询 query_busy 在 3 秒窗口内有限重试，沿用同一次写操作的 request_id；持续繁忙时返回结构化诊断。

执行前重新核对方案与来源，编码、封装、关闭、媒体验证、哈希和无覆盖发布继续由现有链路完成。失败不发布正式文件；清理只处理登记身份下的临时资源。SQLite 从版本 3 逐级迁移到版本 6，保留历史和正式输出。旧等待计划标为 interrupted / plan_required，需重新分析并创建任务。升级前通过旧客户端正式退出旧 Worker。详见 [数据库迁移](p1-database.md#sqlite-4-队列置顶)。

## 构建与验收入口

现有本机 FFmpeg 未启用 WebP 编码时，可构建项目独立 SDK。依赖本机 C 工具链及 x264、lame、webp 开发文件：

```sh
bash scripts/build/media-sdk-macos.sh
bash scripts/build/macos.sh
```

SDK 源码固定为 FFmpeg 9.0.2 并校验 SHA-256，安装在忽略的 `.workspace/p2-sdk/runtime`。构建脚本优先使用该 SDK；也可通过 FFMPEG_PKG_CONFIG_PATH 指定匹配 SDK。包内探测要求完整视频、音频和图片编解码器。`patch-webp.py` 让 libwebp 无损模式保留全透明像素下的 RGB；其他 SDK 也应应用该源码补丁并运行像素验收。

Windows 使用匹配头文件与 DLL 的 FFmpegRoot，包含 libx264、libmp3lame、libwebp 及其运行依赖；编译 FFmpeg 前可执行 `python scripts/build/patch-webp.py FFmpegSource`。构建后使用 Windows 清单记录实际结果。

新能力验收为 `scripts/test/p2_toolbox.py`；核心协议回归为 `v6_integration.py`。原转换、生命周期、目标体积、写满边界和独立包脚本同步使用 v6 测试入口。先构建结束，再运行测试，避免替换正在验收的运行组件。
