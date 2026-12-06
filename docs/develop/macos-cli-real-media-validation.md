# macOS CLI 实拍和录屏压缩验收

2026-12-01，在 Apple M2 Pro、macOS 27.2.1 上，从解压后的独立 CLI 添加素材、等待任务、读取成品路径，再用 FFmpeg 和 macOS AVFoundation 读到片尾。单文件上限设为 **2,000,000 字节**。同一组 7 个输入分别用文件列表和目录提交，两次都是 4 个成品、3 个预期失败，成功文件逐字节一致。[逐项数据、哈希和原始素材链接](macos-cli-real-media-results.json)

## 成品

| 输入 | 原始字节 | 成品字节 | 完整解码视频帧 | 核验结果 |
| --- | ---: | ---: | ---: | --- |
| Galaxy S7 实拍，1920 × 1080 | 27,597,414 | 1,950,490 | 382 | 横屏方向一致，AAC 原生解码后每声道 614,336 个采样与原片逐样本相同 |
| Mac 原始可变帧率录屏，1544 × 1142 | 4,992,134 | 1,918,101 | 1,255 | 保持无声，帧间隔从 16.667 到 616.667 毫秒，片尾停留一致 |
| Xcode 带讲解演示，1920 × 1080 | 2,322,532 | 1,920,639 | 688 | 声音领先首个编码视频帧 60.333 毫秒，压缩前后相同 |
| 巴黎铁塔竖拍，1080 × 1920 | 14,704,688 | 1,966,337 | 557 | 保持竖屏方向，原生音频每声道 995,264 个采样逐样本相同 |

四份成品共 2,882 帧。所有视频帧的呈现时间戳与对应输入相同。把每帧缩小到 64 × 64 亮度图，对比原方向和另外七种旋转、镜像组合，四份成品的原方向误差均最低。macOS 读取的显示变换也逐项相同。

三份有声素材的各个 AAC 包内容、时间戳和时长均与输入一致。FFmpeg 解码的整轨 PCM 哈希分别匹配。AVFoundation 另行解码，三组原生 PCM 哈希、采样数和首末音频时间也分别匹配。Galaxy 和竖拍成品的原生视频轨结束时间与输入相差 11 微秒，约为一个视频时钟刻度。Xcode 和 Mac 录屏的原生视频轨结束时间均与输入一致。[原生音频复核程序](../../scripts/test/macos_aac_priming.swift)

Mac 录屏的最后一帧在 83.106667 秒出现，视频采样时间线结束于 83.156667 秒，原片另有播放编辑记录，让最后一帧停留到 83.628333 秒。成品保留了这三个时间。该文件首个临时输出为 2,008,428 字节，CLI 自动降低码率，发布了 1,918,101 字节的成品。

## 混合批次和调用结果

两个批次把以下三项放在 Galaxy 实拍与 Mac 录屏之间。三项均未发布成品，后面的 Mac 录屏、Xcode 演示和竖拍均继续完成。

| 输入 | CLI 提示或原因码 |
| --- | --- |
| 带 −90° 显示矩阵的 4K 瀑布视频 | 首条原因说明当前无法保留旋转或镜像后的显示方向，原因码为 `orientation_unavailable` |
| iPhone 12 Pro HLG、Dolby Vision Profile 8 视频，带 −90° 显示矩阵 | 首条原因明确指出 HLG HDR 色彩，下一条说明方向标记，对应 `hdr_unavailable`、`orientation_unavailable` |
| 截取 Galaxy 原片头部 128 字节的坏文件 | 返回 `media_unreadable` 和文件路径 |

普通终端逐一打印成品路径、字节数和失败原因。JSON 返回逐项任务与诊断。两个批次均以退出码 4 表示存在失败项。用同一请求 ID 重放文件列表，普通终端和 JSON 模式都返回原任务，已有成品内容未变。两轮共创建 8 个处理任务，收尾后任务工作目录和临时成品均为 0，SQLite 完整性检查通过。

核对默认入口时，曾有一次在 Worker 启动后立即停止，命令回执超时。CLI 现在会用同一请求 ID 重试一次，也会识别已经退出的 Worker。最终包连续 8 次冷启动后立即停止均成功。另用可控回执分别复核了超时重试和回执丢失前已完成退出两种情况。[停止回执回归](../../scripts/test/cli_shutdown_retry.py)

## 本次修复与回归

旧候选把未标注像素宽高比的 Galaxy 原片和 Mac 录屏都拒绝了，另外两份带标记的视频只提示轨道数量。现在完整保留未标注的像素宽高比，明确标记为非方形的像素仍有单独诊断。文件列表遇到无法共同规划的素材时，CLI 复用已有分析逐项规划，保留可执行任务及失败原因。

独立原生解码还发现，旧式 AAC 的隐含编码延迟在重新封装后会被解释成零，Galaxy 声音因此晚了 2,112 个采样，即 44 毫秒。现按源轨道保留 AAC 延迟的表达方式。带片尾停留的完整视频同时保留视频采样时长和播放编辑时长。超限修正采用实测封装开销，并给下一遍编码预留体积余量。[Apple 对 AAC 延迟的说明](https://developer.apple.com/documentation/quicktime-file-format/using_track_structures_to_represent_encode_delay_explictly)

最终包通过 12 项目标体积回归、16 项核心集成检查，以及目录批量、多路径、幂等重放、录屏片尾、原生 AAC 和优先队列回归。Rust 的 FLL、Worker 和 CLI 共 12 项单元测试通过。[批量及真实解码回归](../../scripts/test/cli_directory.py) · [目标体积回归](../../scripts/test/target_size.py) · [核心流程](../../scripts/test/v6_integration.py)

## 素材和本地交付

Galaxy 原片来自 GSMArena 相机评测，Mac 原始录屏来自 krunai 项目。Xcode 演示取自 WWDC23 的 *Discover String Catalogs*，请求从 1 分 42 秒处截取 20 秒，按关键帧回溯后实际得到 23.0166 秒，视频与讲解音轨直接复制。竖拍、旋转与 HDR 原片取自 Immich 固定版本的测试素材库。[Galaxy S7 样片](https://www.gsmarena.com/samsung_galaxy_s7-review-1408p8.php) · [krunai 录屏](https://github.com/slp/krunai/blob/818a4ea07481b1d843720a480f6e438f2cae4218/README.md#demo) · [Apple 带讲解演示](https://developer.apple.com/videos/play/wwdc2023/10155/?time=102) · [Immich 素材库](https://github.com/immich-app/test-assets/tree/4eec414c98bb65781b63160dc11b56044b2c6c40/videos)

项目内的 `outputs/macos-cli-real-media-20261201/` 包含独立 CLI 包、四份成品、本文和逐项 JSON。`inputs/` 保存用于这两次提交的七个输入。包名为 `framelean-cli-macos-arm64.zip`，SHA-256 为 `6b84574f985e1340918b638337ccdab8933cc7c15fdbab8d1e3241de2b9be3dd`。测试使用该 ZIP 解压出的 CLI、Worker 和 FLL，运行目录和数据库均独立。解压校验及包内二进制签名验证通过。项目默认入口 `outputs/cli-macos/framelean` 已更新，目录内 24 个文件的哈希与包内逐一相同。

从项目根目录执行以下命令，可在新的临时目录中复测同一批输入。混合批次的预期退出码为 4。

```sh
(
  run_dir=$(mktemp -d)
  export FRAMELEAN_RUNTIME_DIR="$run_dir/runtime"
  export FRAMELEAN_DATA_DIR="$run_dir/data"
  mkdir "$run_dir/out"
  trap 'outputs/cli-macos/framelean worker stop >/dev/null' EXIT
  outputs/cli-macos/framelean --json compress \
    outputs/macos-cli-real-media-20261201/inputs \
    --target-size 2MB --output "$run_dir/out" --wait
)
```
