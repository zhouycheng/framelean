# macOS 压缩可靠性验收

2026-11-29，在 Apple Silicon、macOS 27.2.1 上，从 `develop/next` 的本地工作区（基线 `ee96354`）重建了 CLI 和桌面应用。以下实测使用解压后的候选包和独立任务数据库。[逐项验收结果](macos-compression-results.json)

2026-11-30 补测了 60 分钟 1080p、30 分钟 4K 和两组共 300 项的连续批量压缩，记录了完整解码、体积上限、坏文件后的队列行为及内存和临时文件占用。[长视频与批量验收报告](macos-long-compression-validation.md)

## 压缩结果

| H.264/AAC 输入 | 输入字节 | 设置上限 | 输出字节 | 视频帧数 |
| --- | ---: | ---: | ---: | ---: |
| 90 秒，320 × 180 | 9,937,760 | 5,000,000 | 4,952,902 | 2,160 |
| 120 秒，1280 × 720 | 91,650,939 | 20,000,000 | 19,684,844 | 2,880 |

两份输出均由独立 FFmpeg 完整解码，逐帧呈现时间戳与输入一致。90 秒输出还用 macOS AVPlayer 实际播放并读取了视频帧。120 秒样片另外核对了输入文件的 SHA-256 和输出 AAC 数据，音轨数据与输入一致。

## 中断与恢复

| 场景 | 实测结果 |
| --- | --- |
| 关闭桌面窗口 | 从桌面 ZIP 启动应用，用 CLI 递归提交 720p 样片。原生窗口能读到素材名。编码中插入急件，关闭窗口后重新打开，应用连回同一个 Worker。急件完成后原任务从暂停点继续，首次执行即输出了上表中的 720p 文件。 |
| 急件失败或取消 | 将急件的上限设为 1 字节后，急件报错，原任务继续，后面的两项按原序完成。取消急件后，原先手动暂停的任务保持暂停。 |
| 编码中取消 | 分别在单遍编码和双遍编码中验证暂停与恢复。取消已暂停的任务后，临时输出、两遍编码统计目录均清除，后继任务成功。 |
| 抢占期间强制结束 Worker | 原任务和急件的两个编码进程均退出。重启后两次执行标记为已中断，队列暂停，原等待项仍在。半成品清除，两项分别从头重试成功，每项只登记一个正式结果。 |
| 源损坏、重名或磁盘写满 | 可读但后段损坏的视频在执行阶段失败。重名保留既有文件。专用 64 MiB 测试卷写满时，编码失败且源文件摘要一致。数据库卷写满时事务回滚，重启后等待项保留。 |
| 旧任务数据库 | 在真实 SQLite 2 数据库副本上升级到版本 6。5 个任务、5 次执行、5 个输出的登记信息保留，包括输出路径、大小和 SHA-256。新版 Worker 能逐项查询，数据库完整性和外键检查通过。 |

## 复测入口

- 目标体积专项通过 12 组，覆盖 MP4/MKV、有无音轨、HEVC 输入、可变帧率、音画偏移、尺寸控制、预算拒绝和写入正式结果前的大小复核。[目标体积测试](../../scripts/test/target_size.py)
- 视频格式与预设通过 18 组，其中 12 类输入分别执行压缩、转换并输出 MP4、MKV，共 48 种组合。核心回归通过 16 组，任务生命周期通过 8 组，压缩的存储和时间边界通过 4 组。[格式矩阵](../../scripts/test/p2_conversion.py) · [核心回归](../../scripts/test/v6_integration.py) · [生命周期](../../scripts/test/p2_lifecycle.py) · [存储边界](../../scripts/test/media_edges.py)
- 目录批量、队列重排、提交插队、执行暂停和抢占均使用真实 Worker 与编码进程。抢占回归含强制结束 Worker 后的双任务清理与重试。[目录批量](../../scripts/test/cli_directory.py) · [暂停与恢复](../../scripts/test/cli_execution_pause.py) · [抢占回归](../../scripts/test/cli_preempt.py)
- 媒体工具箱另通过 23 组，覆盖音频无损转换与三档有损预设、图片透明度和元数据保留、视频规则分段。[工具箱测试](../../scripts/test/p2_toolbox.py)
- Rust 通过 14 项测试。Flutter 通过 6 项桌面相关测试，包含真实 Worker 的压缩、重连和历史查询。静态分析通过。[Flutter 运行测试](../../desktop-client/test/runtime_test.dart)

从仓库根目录执行以下命令可复测抢占和恢复。样片取自公开影片《Big Buck Bunny》的第 120 至 210 秒。测试会创建独立的运行与数据目录。[素材来源与许可](p0-validation.md)

```sh
bash scripts/build/macos.sh
python3 scripts/test/prepare_media.py
media=.workspace/p0-media
sample="$media/bbb-90s.mp4"
if [ ! -f "$sample" ]; then
  ffmpeg -v error -ss 120 -i "$media/BigBuckBunny_320x180.mp4" -t 90 \
    -map 0:v:0 -map 0:a:0 -c copy -movflags +faststart "$sample"
fi
runtime=outputs/cli-macos
python3 scripts/test/cli_preempt.py \
  --cli "$runtime/framelean" --engine "$runtime/framelean-engine" \
  --library "$runtime/libframelean_fll.dylib" \
  --sample "$sample"
```

## 本地候选包

两个 ZIP 均通过完整性和重复条目检查。解压后的 CLI 和桌面应用内置的 24 个运行文件逐个 SHA-256 一致，签名校验通过。独立 CLI 在仅含系统命令的 PATH 下完成压缩。包采用本机 ad-hoc 签名。

| 仓库内位置 | ZIP 的 SHA-256 |
| --- | --- |
| `outputs/framelean-compression-cli-macos-arm64.zip` | `ffa4e3862fc16df9e610814016f36fd92c2ad58529f40acb6b41ce1a1434e98a` |
| `outputs/framelean-compression-desktop-macos-arm64.zip` | `0a2ce6aa32308e9e9f7f54ea2242326d622d87156ee4e9cc3a25cd94b5da3f79` |
