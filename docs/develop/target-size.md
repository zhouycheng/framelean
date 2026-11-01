# 目标体积压缩与显式尺寸控制

实现日期：2026-11-01。HTTP 5 / FLL JSON 4 / MediaFacts 3 / ExecutionPlan 3 / C ABI 1 / SQLite 3。macOS 验证结果另记；Windows 待用户实测。

## CLI

```sh
framelean compress input.mov --target-size 20MB --output out --wait
framelean compress input.mkv --target-size 20MiB --max-height 720 --format mp4 --output out
framelean compress input.mov --preset balanced --max-height 1080 --output out
framelean analyze input.mov --profile size_budget --wait
framelean options ANALYSIS_ID --target-size 20MB --max-height 720
framelean plan ANALYSIS_ID --target-size 20MB --max-height 720
```

输出目录先创建。大小为带 B / MB / MiB 单位的正整数；MB=1,000,000 bytes，MiB=1,048,576 bytes。目标是每个完整输出文件的严格上限。`--target-size` 和 `--preset` 互斥；未指定目标时默认 balanced。`--max-height` 为 480/720/1080，按高度等比缩小到偶数尺寸，不放大，不自动降档。压缩继续生成新结果，质量和源文件大小不构成目标体积模式的承诺。

批量仍整批预检查；入队后各项分别执行。目标过小、音频及封装预算无法容纳、无共同方案时返回退出码 2；编码或有界修正失败返回 4。退出观察不取消后台任务。

## 分析、方案和执行

普通分析 profile 为 basic；size_budget 完整扫描数据包，统计 AAC 字节、包数量及视频时间跨度，支持进度和取消。分析由 Worker 串行重任务槽位执行；短查询只读取已保存事实。缓存匹配源指纹、分析版本和档位。`compress --target-size` 自动申请 size_budget 分析；引用旧 analysis_id 时创建新的不可变分析，保留原记录。显式 options/plan 需要先取得对应完整分析。

HTTP `/v5/analyze` 增加 `profile`。options、plan、execute 的 intent 增加可选 `target_bytes`、`max_height`。Selection 的目标体积候选为 `target_size`。FLL 根据完整媒体事实筛选候选；预算未知时返回 needs_size_analysis，预算不足时返回 size_budget_insufficient。

ExecutionPlan 的 video 参数用带标签的 rate_control 区分 crf 与 two_pass。目标模式保存 bitrate、target_bytes、audio_bytes、max_corrections=1；尺寸来自显式目标。resource_hint 包含输出预算和统计工作目录空间估计。执行器消费方案策略，实际修正参数进入执行报告。

初始视频预算扣除 AAC 字节和 max(64 KiB, 目标的 2%) 封装预留。通过 libav/libx264 首遍统计、第二遍输出；超限后依据真实视频载荷和封装开销降低码率，至多再编码一次。保留 AAC、视频帧时间戳和相对音视频偏移；缩放使用 libswscale。关闭文件后校验真实字节数及媒体事实，达标后才发布。已知预算不足 1 kbit/s 的方案拒绝；上限不代表画质下限。

阶段通过 SSE 的 event.phase 展示 pass1/pass2/size_correction，扫描使用 scanning；数据库执行状态保持 running，最终进入 validating/publishing。遍次结束不等于正式完成。报告保存实际码率、输出大小与视频有效载荷，失败也保留已取得的报告。

## 数据与恢复

SQLite 2→3 事务迁移增加执行记录 workspace_path/workspace_identity_json 和分析记录 analysis_profile，ER 图见数据库说明。统计目录在应用数据目录 work/attempt_id，正式输出临时文件继续在目标卷。先登记路径，再创建并登记目录身份，最后启动 Host。目录只能清理已知统计文件名；身份变化、额外文件或符号链接保留并诊断。cleanup_state 覆盖两类临时资源。

Worker 检查工作卷和输出卷空间估计；同卷时合并预算。这是预检，运行时仍处理写满错误。取消先持久化，超过 3 秒回收 Host；重启后执行标为中断并清理登记资源。编码遍次不续作，用户重试新增执行记录。

历史、输出和旧发布登记保留；旧等待计划要求重新分析规划。旧 Worker 需通过对应旧客户端正式退出，再启动新版。默认数据目录名称仍为 data-v2，与 SQLite user_version 分开。运行时依赖从包内定位。

## 验证入口

先构建完成，再运行测试，避免替换测试使用中的组件。

```sh
bash scripts/build/macos.sh
args=(--engine outputs/cli-macos/framelean-engine --library outputs/cli-macos/libframelean_fll.dylib --cli outputs/cli-macos/framelean --sample .workspace/p0-media/bbb-30s.mp4)
python3 scripts/test/target_size.py "${args[@]}"
python3 scripts/test/v5_integration.py "${args[@]}"
python3 scripts/test/p2_conversion.py "${args[@]}"
python3 scripts/test/p2_lifecycle.py "${args[@]}"
```

FFmpeg CLI 只用于测试素材和独立验证。Windows 需特别核验中文统计目录、文件锁、两遍编码各阶段取消/中断、VHD 写满及旧数据库副本升级。Flutter 使用 v5，展示目标、尺寸和阶段；本批参数从 CLI 设置。
