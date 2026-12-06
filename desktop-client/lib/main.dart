import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

import 'android_compression_page.dart';
import 'engine_gateway.dart';
import 'export_dialog.dart';
import 'processing_model.dart';

void main() => runApp(const FrameLeanApp());

class FrameLeanApp extends StatelessWidget {
  const FrameLeanApp({super.key});
  @override
  Widget build(BuildContext context) => MaterialApp(
    title: 'FrameLean',
    debugShowCheckedModeBanner: false,
    theme: ThemeData(
      colorScheme: ColorScheme.fromSeed(seedColor: const Color(0xff245cbe)),
      useMaterial3: true,
    ),
    home: Platform.isAndroid
        ? const AndroidCompressionPage()
        : const ProcessingPage(),
  );
}

class ProcessingPage extends StatefulWidget {
  const ProcessingPage({super.key});
  @override
  State<ProcessingPage> createState() => _Page();
}

class _Page extends State<ProcessingPage> {
  final model = ProcessingModel(EngineGateway());
  final selected = <String>{};
  String? selectedPreset;
  String operation = 'compress';
  String splitProfile = 'split';
  bool get advising => operation == 'split' && splitProfile != 'split';
  bool bySize = false;
  String targetMb = '5';
  int? maxHeight;
  bool get targetMode => operation == 'compress' && bySize;
  String get profile => operation == 'split'
      ? splitProfile
      : targetMode
      ? 'size_budget'
      : 'basic';
  static const channel = MethodChannel('framelean/lifecycle');
  static const labels = {
    'queued': '等待处理',
    'running': '处理中',
    'validating': '校验输出',
    'publishing': '正在完成',
    'reconciling': '等待核对结果',
    'succeeded': '已完成',
    'failed': '失败',
    'canceled': '已取消',
    'interrupted': '已中断',
  };
  @override
  void initState() {
    super.initState();
    model.start();
    channel.setMethodCallHandler((c) async {
      if (c.method == 'requestExit') await quit();
      return false;
    });
  }

  @override
  void dispose() {
    channel.setMethodCallHandler(null);
    model.dispose();
    super.dispose();
  }

  Future<void> openOutput(String path, {bool reveal = false}) async {
    try {
      if (!await File(path).exists()) throw StateError('找不到输出文件');
      final result = await Process.run(
        Platform.isMacOS ? 'open' : 'explorer.exe',
        [if (reveal) Platform.isMacOS ? '-R' : '/select,', path],
      );
      if (Platform.isMacOS && result.exitCode != 0) {
        throw StateError('无法打开输出文件');
      }
    } catch (error) {
      if (mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('$error')));
      }
    }
  }

  Future<void> quit() async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (c) => AlertDialog(
        title: const Text('退出 FrameLean'),
        content: const Text('停止当前处理并暂停队列。等待任务会保留，下次启动后可继续。'),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(c, false),
            child: const Text('返回'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(c, true),
            child: const Text('退出软件'),
          ),
        ],
      ),
    );
    if (yes != true) return;
    try {
      await model.shutdown();
      exit(0);
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('$e')));
      }
    }
  }

  String mediaDescription(dynamic m) {
    if (m is! Map) return '';
    final tracks = (m['tracks'] as List? ?? []).cast<Map>();
    if (m['media_kind'] == 'audio') {
      final a = tracks.firstOrNull?['audio'];
      return '${tracks.firstOrNull?['codec']?['value'] ?? '?'} · ${a?['sample_rate']?['value'] ?? '?'} Hz · ${a?['channel_layout']?['value'] ?? '声道未知'}';
    }
    if (m['media_kind'] == 'image') {
      final v = tracks.firstOrNull?['video'];
      return '${v?['width']?['value'] ?? '?'} × ${v?['height']?['value'] ?? '?'} · ${tracks.firstOrNull?['codec']?['value'] ?? '?'} · ${m['image']?['alpha'] == true ? '含透明像素' : '不透明'}';
    }
    final videos = tracks.where((t) => t['kind'] == 'video').toList();
    final audio = tracks.where((t) => t['kind'] == 'audio').toList();
    final v = videos.isEmpty ? null : videos.first['video'];
    final duration = m['duration_us']?['value'] as num?;
    return '${v?['width']?['value'] ?? '?'} × ${v?['height']?['value'] ?? '?'} · ${duration == null ? '时长未知' : '${(duration / 1000000).toStringAsFixed(2)} 秒'} · ${videos.isEmpty ? '无视频轨' : videos.first['codec']?['value'] ?? '编码未知'} · ${audio.isEmpty ? '无音轨' : '${audio.length} 条音轨'}';
  }

  Future<void> history(String id) async {
    try {
      final detail = await model.gateway.call('task', {'task_id': id});
      if (!mounted) return;
      await showDialog<void>(
        context: context,
        builder: (c) => AlertDialog(
          title: Text('执行历史 · 共 ${detail['attempt_count']} 次'),
          content: SizedBox(
            width: 600,
            child: SingleChildScrollView(
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  if (ProcessingModel.metadataNotice(detail).isNotEmpty)
                    SelectableText(ProcessingModel.metadataNotice(detail)),
                  for (final e in detail['attempts'] as List)
                    SelectableText(
                      '第 ${e['attempt_number']} 次 · ${labels[e['status']] ?? e['status']}\n${e['error_json']?['message'] ?? ProcessingModel.encodingNotice(e)}',
                    ),
                  if (detail['next_cursor'] != null)
                    const Text('此处显示最近 50 次；完整历史可通过 CLI 分页查询。'),
                ],
              ),
            ),
          ),
          actions: [
            TextButton(
              onPressed: () => Navigator.pop(c),
              child: const Text('关闭'),
            ),
          ],
        ),
      );
    } catch (e) {
      if (mounted) {
        ScaffoldMessenger.of(context)
            .showSnackBar(SnackBar(content: Text('$e')));
      }
    }
  }

  Widget adviceRow(Map<String, dynamic> row) {
    final id = row['id'] as String;
    final advice = row['media_json']?['advice'];
    final ranges = advice?['ranges'] as List? ?? [];
    final preset = switch (advice?['preset']) {
      'small' => '体积优先',
      'balanced' => '均衡',
      'quality' => '画质优先',
      final value => value,
    };
    final pending = ['queued', 'running'].contains(row['status']);
    final enabled = model.connected && !model.submitting;
    final apply = model.canApplyAdvice(id) && ranges.isNotEmpty;
    return ListTile(
      title: Text(row['input']),
      subtitle: Text(
        [
          labels[row['status']] ?? row['status'],
          if (row['error_json'] != null) row['error_json']['message'],
          if (advice != null) ...[
            '建议预设 $preset · ${ranges.length} 段',
            for (final r in ranges)
              '${r['start_us'] / 1000000}–${r['end_us'] / 1000000} 秒',
            if (advice['model'] != null)
              '本机识别 ${advice['model']['name']} · ${advice['model']['inferences']} 次',
          ],
        ].join('\n'),
      ),
      trailing: TextButton(
        onPressed: !enabled
            ? null
            : () async {
                if (pending) {
                  await model.command('cancel', {'analysis_id': id});
                } else if (apply) {
                  final directory = model.outputDirectory.isEmpty
                      ? await getDirectoryPath()
                      : model.outputDirectory;
                  if (!mounted || directory == null) return;
                  model.setOutput(directory);
                  await model.applyAdvice(id);
                } else {
                  await model.analyze([row['input']], profile: profile);
                }
              },
        child: Text(
          pending
              ? '取消分析'
              : apply
              ? '按建议执行分段'
              : '重新分析',
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: model,
    builder: (context, _) {
      final ready = model
          .rows('analyses')
          .where(
            (a) =>
                a['status'] == 'succeeded' &&
                (operation != 'compress' ||
                    model.canProcess(a['id'] as String)) &&
                (profile == 'basic' || a['analysis_profile'] == profile) &&
                (!targetMode || a['media_json']?['media_kind'] == 'video'),
          )
          .map((a) => a['id'] as String)
          .toSet();
      selected.removeWhere((id) => !ready.contains(id));
      final presets = model.presetsFor(selected);
      if (!presets.any((p) => p['id'] == selectedPreset)) selectedPreset = null;
      return Scaffold(
        appBar: AppBar(
          title: const Text('FrameLean · 媒体处理'),
          actions: [TextButton(onPressed: quit, child: const Text('退出软件'))],
        ),
        body: ListView(
          padding: const EdgeInsets.all(24),
          children: [
            Text(
              model.connected
                  ? '后台已连接 · ${model.paused ? '队列已暂停' : '队列运行中'}'
                  : '正在连接后台',
            ),
            SegmentedButton<String>(
              segments: const [
                ButtonSegment(value: 'compress', label: Text('压缩')),
                ButtonSegment(value: 'convert', label: Text('格式转换')),
                ButtonSegment(value: 'split', label: Text('视频分段')),
              ],
              selected: {operation},
              onSelectionChanged: (v) => setState(() {
                operation = v.single;
                selected.clear();
                selectedPreset = null;
              }),
            ),
            if (operation == 'split') ...[
              SegmentedButton<String>(
                segments: const [
                  ButtonSegment(value: 'split', label: Text('手动设置')),
                  ButtonSegment(value: 'advice', label: Text('传统分析')),
                  ButtonSegment(value: 'advice_ai', label: Text('本机 AI 分析')),
                ],
                selected: {splitProfile},
                onSelectionChanged: model.submitting
                    ? null
                    : (v) => setState(() {
                        splitProfile = v.single;
                        selected.clear();
                      }),
              ),
              if (advising)
                const Text('每次分析一个视频。点击“按建议执行分段”后，才会按建议区间和预设生成 MP4。'),
            ],
            if (operation == 'compress')
              SegmentedButton<bool>(
                segments: const [
                  ButtonSegment(value: false, label: Text('按画质')),
                  ButtonSegment(value: true, label: Text('按目标大小')),
                ],
                selected: {bySize},
                onSelectionChanged: model.submitting
                    ? null
                    : (v) => setState(() {
                        bySize = v.single;
                        selected.clear();
                      }),
              ),
            if (operation == 'compress') ...[
              Wrap(
                spacing: 16,
                children: [
                  DropdownButton<HdrMode>(
                    value: model.hdr,
                    items: [
                      for (final mode in HdrMode.values)
                        DropdownMenuItem(
                          value: mode,
                          child: Text('HDR · ${mode.label}'),
                        ),
                    ],
                    onChanged: model.submitting
                        ? null
                        : (v) => model.selectVideo(hdr: v),
                  ),
                  DropdownButton<VideoEncoder>(
                    value: model.encoder,
                    items: [
                      for (final mode in VideoEncoder.values)
                        DropdownMenuItem(value: mode, child: Text(mode.label)),
                    ],
                    onChanged: model.submitting
                        ? null
                        : (v) => model.selectVideo(encoder: v),
                  ),
                ],
              ),
              if (model.hdr != HdrMode.defaults ||
                  model.encoder != VideoEncoder.software)
                const Text('自定义 HDR 和硬件编码仅适用于视频。混合处理图片或音频时，请恢复默认 HDR 和软件编码。'),
              if (model.hdr == HdrMode.sdr)
                const Text('HDR 视频将转换为 SDR，成品的亮度和色彩范围会改变。'),
              SegmentedButton<MetadataPolicy>(
                segments: [
                  for (final policy in MetadataPolicy.values)
                    ButtonSegment(value: policy, label: Text(policy.label)),
                ],
                selected: {model.policy},
                onSelectionChanged: model.submitting
                    ? null
                    : (values) => model.selectPolicy(values.single),
              ),
              Text(
                model.policy == MetadataPolicy.strict
                    ? '无法完整保留元数据的文件会停止处理。'
                    : '部分辅助轨道和动态 HDR 元数据可能丢失。添加媒体后可在分析列表查看每个文件的影响。',
              ),
            ],
            if (targetMode) ...[
              TextFormField(
                initialValue: targetMb,
                decoration: const InputDecoration(
                  labelText: '每个视频的大小上限（MB）',
                  helperText: '1 MB = 1,000,000 字节',
                ),
                keyboardType: const TextInputType.numberWithOptions(
                  decimal: true,
                ),
                onChanged: (v) => targetMb = v,
              ),
              DropdownButton<int>(
                value: maxHeight ?? 0,
                items: [
                  const DropdownMenuItem(value: 0, child: Text('保留原分辨率')),
                  for (final h in [480, 720, 1080])
                    DropdownMenuItem(value: h, child: Text('最大高度 ${h}p')),
                ],
                onChanged: (v) => setState(() => maxHeight = v == 0 ? null : v),
              ),
            ],
            if (model.error != null)
              SelectableText(
                model.error!,
                style: TextStyle(color: Theme.of(context).colorScheme.error),
              ),
            Wrap(
              spacing: 12,
              children: [
                FilledButton(
                  onPressed: !model.connected || model.submitting
                      ? null
                      : () async {
                          if (advising) {
                            final requested = profile;
                            final file = await openFile();
                            if (file != null && mounted) {
                              await model.analyze([
                                file.path,
                              ], profile: requested);
                            }
                            return;
                          }
                          final files = await openFiles();
                          await model.analyze(
                            files.map((f) => f.path).toList(),
                            profile: profile,
                          );
                        },
                  child: Text(advising ? '选择视频并获取建议' : '添加媒体'),
                ),
                if (operation == 'compress' && selected.isEmpty)
                  OutlinedButton(
                    onPressed: !model.connected || model.submitting
                        ? null
                        : () async {
                            final files = await openFiles();
                            if (!mounted || files.isEmpty) return;
                            if (model.outputDirectory.isEmpty) {
                              model.setOutput(
                                File(files.first.path).parent.path,
                              );
                            }
                            await model.compressPaths(
                              files.map((file) => file.path).toList(),
                              targetMb: targetMode ? targetMb : null,
                              maxHeight: targetMode ? maxHeight : null,
                            );
                          },
                    child: const Text('选择文件并压缩'),
                  ),
                OutlinedButton(
                  onPressed: !model.connected || model.submitting
                      ? null
                      : () => model.command(
                          model.paused ? 'queue/resume' : 'queue/pause',
                          {},
                        ),
                  child: Text(model.paused ? '继续队列' : '暂停队列'),
                ),
                TextButton(
                  onPressed: () async {
                    final p = await getDirectoryPath();
                    if (p != null) model.setOutput(p);
                  },
                  child: const Text('选择输出目录'),
                ),
              ],
            ),
            SelectableText(
              '输出目录：${model.outputDirectory.isEmpty ? '选择文件后默认为同目录' : model.outputDirectory}',
            ),
            const SizedBox(height: 16),
            Text('分析列表', style: Theme.of(context).textTheme.titleLarge),
            for (final a
                in model
                    .rows('analyses')
                    .where(
                      (a) => !advising || a['analysis_profile'] == profile,
                    ))
              if (advising)
                adviceRow(a)
              else if ((operation == 'split' || targetMode) &&
                  a['status'] == 'succeeded' &&
                  a['media_json']?['media_kind'] != 'video')
                ListTile(
                  title: Text(a['input']),
                  subtitle: Text(targetMode ? '目标大小压缩适用于视频文件' : '分段适用于视频文件'),
                )
              else if (profile != 'basic' &&
                  a['status'] == 'succeeded' &&
                  a['analysis_profile'] != profile)
                ListTile(
                  title: Text(a['input']),
                  trailing: TextButton(
                    onPressed: model.submitting || !model.connected
                        ? null
                        : () => model.analyze([
                            a['input'] as String,
                          ], profile: profile),
                    child: Text(targetMode ? '分析体积预算' : '分析分段边界'),
                  ),
                )
              else if (operation == 'compress' &&
                  a['status'] == 'succeeded' &&
                  !model.canProcess(a['id'] as String))
                ListTile(
                  title: Text('${a['input']}'),
                  subtitle: Text(
                    '${mediaDescription(a['media_json'])}\n${model.unavailableReason(a['id'] as String)}',
                  ),
                )
              else
                CheckboxListTile(
                  value: selected.contains(a['id']),
                  onChanged: a['status'] != 'succeeded'
                      ? null
                      : (v) => setState(() {
                          if (v == true) {
                            selected.add(a['id'] as String);
                          } else {
                            selected.remove(a['id']);
                          }
                        }),
                  title: Text('${a['input']}'),
                  subtitle: Text(
                    [
                      '${labels[a['status']] ?? a['status']}',
                      '${mediaDescription(a['media_json'])} ${a['error_json']?['message'] ?? ''}'
                          .trim(),
                      if (operation == 'compress')
                        ProcessingModel.metadataNotice(model.choices[a['id']]),
                    ].where((line) => line.isNotEmpty).join('\n'),
                  ),
                  secondary:
                      a['status'] == 'interrupted' || a['status'] == 'failed'
                      ? IconButton(
                          tooltip: '重新分析',
                          onPressed: () => model.analyze([
                            a['input'] as String,
                          ], profile: profile),
                          icon: const Icon(Icons.refresh),
                        )
                      : null,
                ),
            if (model.analysisCursor != null)
              TextButton(
                onPressed: () => model.loadMore('analyses'),
                child: const Text('更多媒体'),
              ),
            if (operation == 'compress' && !targetMode && presets.isNotEmpty)
              Row(
                children: [
                  const Text('压缩预设：'),
                  DropdownButton<String>(
                    value:
                        selectedPreset ?? presets.firstOrNull?['id'] as String?,
                    items: presets
                        .map(
                          (p) => DropdownMenuItem<String>(
                            value: p['id'] as String,
                            child: Text(p['label'] as String),
                          ),
                        )
                        .toList(),
                    onChanged: model.submitting
                        ? null
                        : (value) => setState(() => selectedPreset = value),
                  ),
                ],
              ),
            if (operation == 'compress' && selected.isNotEmpty)
              FilledButton(
                onPressed: !model.connected || model.submitting
                    ? null
                    : () async {
                        if (model.outputDirectory.isEmpty) {
                          final directory = await getDirectoryPath();
                          if (directory == null || !mounted) return;
                          model.setOutput(directory);
                        }
                        await model.enqueue(
                          selected.toList(),
                          preset: targetMode ? null : selectedPreset,
                          targetMb: targetMode ? targetMb : null,
                          maxHeight: targetMode ? maxHeight : null,
                        );
                        if (model.submittedTaskIds.isNotEmpty && mounted) {
                          setState(selected.clear);
                        }
                      },
                child: Text('将选中 ${selected.length} 项加入压缩队列'),
              ),
            if (operation != 'compress' && !advising && selected.isNotEmpty)
              FilledButton(
                onPressed: !model.connected || model.submitting
                    ? null
                    : () async {
                        final sources = {
                          for (final a in model.rows('analyses'))
                            if (selected.contains(a['id']))
                              a['id'] as String: a['input'] as String,
                        };
                        final directory = model.outputDirectory.isEmpty
                            ? await getDirectoryPath()
                            : model.outputDirectory;
                        if (directory == null || !context.mounted) return;
                        model.setOutput(directory);
                        final submitted = await showDialog<bool>(
                          context: context,
                          barrierDismissible: false,
                          builder: (_) => ExportDialog(
                            model: model,
                            sources: sources,
                            operation: operation,
                            directory: directory,
                          ),
                        );
                        if (submitted == true && mounted) {
                          setState(selected.clear);
                          await model.refresh();
                        }
                      },
                child: Text(operation == 'convert' ? '选择输出格式' : '设置分段规则'),
              ),
            if (operation == 'compress' && !targetMode)
              const Text('预设表示画质与体积取舍，具体参数由媒体类型决定。输出可能大于原文件。'),
            const SizedBox(height: 24),
            Text('任务与执行历史', style: Theme.of(context).textTheme.titleLarge),
            for (final t in model.rows('tasks')) ...[
              Text(
                '${t['input']}',
                style: Theme.of(context).textTheme.titleMedium,
              ),
              if (t['intent_json']?['operation'] == 'compress' &&
                  t['intent_json']?['preservation'] != null)
                Text(
                  t['intent_json']['preservation'] == 'compatible'
                      ? MetadataPolicy.compatible.label
                      : MetadataPolicy.strict.label,
                ),
              if (ProcessingModel.metadataNotice(t).isNotEmpty)
                SelectableText(ProcessingModel.metadataNotice(t)),
              Text(
                '操作：${t['intent_json']?['operation'] ?? 'compress'} · 方案：${t['plan_json']?['parameters']?['mode'] ?? '待确定'} · 输出：${t['plan_json']?['output']?['container'] ?? '待确定'} · 目标字节：${t['intent_json']?['target_bytes'] ?? '按画质'}${t['plan_json']?['segment'] == null ? '' : ' · 分段 ${t['plan_json']['segment']['index']}：${t['plan_json']['segment']['actual']['start_us'] / 1000000}–${t['plan_json']['segment']['actual']['end_us'] / 1000000} 秒'}',
              ),
              if (t['plan_json']?['parameters']?['audio'] case final Map audio)
                Text(
                  '音频：${audio['codec']} · ${audio['sample_rate']} Hz · ${audio['channels']} 声道 · ${audio['bitrate'] == 0 ? '无损编码' : '${audio['bitrate'] / 1000} kbps'}',
                ),
              if (t['plan_json']?['parameters']?['mode'] == 'image')
                Text(
                  '图片：${t['plan_json']['parameters']['lossless'] == true ? '无损像素' : '有损编码'}',
                ),
              if (t['plan_json']?['segment'] case final Map segment)
                Text(
                  '请求区间：${segment['requested']['start_us'] / 1000000}–${segment['requested']['end_us'] / 1000000} 秒${segment['title'] == null ? '' : ' · 章节：${segment['title']}'}',
                ),
              for (final e
                  in model
                      .rows('attempts')
                      .where((e) => e['task_id'] == t['id']))
                Card(
                  child: Padding(
                    padding: const EdgeInsets.all(12),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        if (model.snapshot['active']?['id'] == e['id'])
                          Text(
                            '阶段：${model.snapshot['active']?['event']?['phase'] ?? model.snapshot['active']?['event']?['state'] ?? '准备中'}',
                          ),
                        Text(
                          '第 ${e['attempt_number']} 次 · ${e['cancel_requested_at'] != null && ['running', 'validating'].contains(e['status']) ? '取消中' : labels[e['status']] ?? e['status']}',
                        ),
                        if (model.snapshot['active']?['id'] == e['id'])
                          LinearProgressIndicator(
                            value:
                                (model.snapshot['active']?['event']?['progress']
                                        as num?)
                                    ?.toDouble(),
                          ),
                        if (e['status'] == 'queued')
                          if (model.snapshot['queue']?['next_attempt_id'] ==
                              e['id'])
                            const Text('下一项执行')
                          else
                            TextButton(
                              onPressed: model.connected && !model.submitting
                                  ? () => model.command('queue/top', {
                                      'task_id': t['id'],
                                    })
                                  : null,
                              child: const Text('置顶'),
                            ),
                        if (e['error_json'] != null)
                          Text('${e['error_json']?['message'] ?? ''}'),
                        if (ProcessingModel.encodingNotice(e).isNotEmpty)
                          SelectableText(ProcessingModel.encodingNotice(e)),
                        if ([
                              'queued',
                              'running',
                              'validating',
                            ].contains(e['status']) &&
                            e['cancel_requested_at'] == null)
                          TextButton(
                            onPressed: !model.connected || model.submitting
                                ? null
                                : () => model.command('cancel', {
                                    'attempt_id': e['id'],
                                  }),
                            child: const Text('取消'),
                          ),
                        if (e['status'] == 'reconciling')
                          TextButton(
                            onPressed: !model.connected || model.submitting
                                ? null
                                : () => model.command('reconcile', {
                                    'task_id': t['id'],
                                  }),
                            child: const Text('重新核对结果'),
                          ),
                        for (final o
                            in model
                                .rows('outputs')
                                .where((o) => o['attempt_id'] == e['id']))
                          Column(
                            crossAxisAlignment: CrossAxisAlignment.start,
                            children: [
                              SelectableText(
                                '结果：${o['final_path']}\n原始 ${t['source_fingerprint']?['size']} 字节 · 实际 ${o['size_bytes']} 字节${t['intent_json']?['target_bytes'] == null ? '' : ' · 上限 ${t['intent_json']['target_bytes']} 字节'}',
                              ),
                              Wrap(
                                children: [
                                  TextButton(
                                    onPressed: () =>
                                        openOutput(o['final_path']),
                                    child: const Text('打开结果'),
                                  ),
                                  TextButton(
                                    onPressed: () => openOutput(
                                      o['final_path'],
                                      reveal: true,
                                    ),
                                    child: const Text('打开结果位置'),
                                  ),
                                ],
                              ),
                            ],
                          ),
                      ],
                    ),
                  ),
                ),
              TextButton(
                onPressed: () => history(t['id'] as String),
                child: const Text('查看执行历史'),
              ),
              if (model
                      .rows('attempts')
                      .where((e) => e['task_id'] == t['id'])
                      .isNotEmpty &&
                  ['failed', 'canceled', 'interrupted'].contains(
                    model
                        .rows('attempts')
                        .lastWhere((e) => e['task_id'] == t['id'])['status'],
                  ))
                TextButton(
                  onPressed: !model.connected || model.submitting
                      ? null
                      : () => model.command('retry', {'task_id': t['id']}),
                  child: const Text('重试任务'),
                ),
            ],
            if (model.taskCursor != null)
              TextButton(
                onPressed: () => model.loadMore('tasks'),
                child: const Text('更多任务'),
              ),
          ],
        ),
      );
    },
  );
}
