import 'package:flutter/material.dart';

import 'processing_model.dart';

int _microseconds(String value) {
  final parts = RegExp(r'^(\d+)(?:\.(\d{1,6}))?$').firstMatch(value.trim());
  if (parts == null) throw const FormatException('秒数需为非负数，最多六位小数');
  final number = int.tryParse(
    '${parts[1]}${(parts[2] ?? '').padRight(6, '0')}',
  );
  if (number == null) throw const FormatException('时间超出范围');
  return number;
}

Map<String, dynamic> splitRule(String rule, String mode, String input) {
  final result = <String, dynamic>{'rule': rule, 'mode': mode};
  if (rule == 'duration') {
    final duration = _microseconds(input);
    if (duration == 0) throw const FormatException('每段时长必须大于零');
    result['duration_us'] = duration;
  } else if (rule == 'ranges') {
    result['ranges'] = [
      for (final line in input.trim().split('\n')) _range(line),
    ];
  }
  return result;
}

Map<String, int> _range(String line) {
  final pair = line.split(':');
  if (pair.length != 2) throw const FormatException('每行输入一个区间，例如 10.25:30');
  final start = _microseconds(pair.first), end = _microseconds(pair.last);
  if (end <= start) throw const FormatException('结束时间必须晚于开始时间');
  return {'start_us': start, 'end_us': end};
}

class ExportDialog extends StatefulWidget {
  const ExportDialog({
    super.key,
    required this.model,
    required this.sources,
    required this.operation,
    required this.directory,
  });
  final ProcessingModel model;
  final Map<String, String> sources;
  final String operation, directory;
  @override
  State<ExportDialog> createState() => _ExportDialogState();
}

class _ExportDialogState extends State<ExportDialog> {
  String rule = 'duration', mode = 'accurate', duration = '60', ranges = '';
  Map<String, dynamic> intent = {};
  List<Map<String, dynamic>> choices = [], plans = [];
  int choice = 0;
  bool busy = false;
  String? error, requestId;

  @override
  void initState() {
    super.initState();
    if (widget.operation == 'convert') advance();
  }

  int get outputCount => plans.fold(
    0,
    (sum, item) => sum + (item['result']['plans'] as List).length,
  );
  Future<void> advance() async {
    if (busy) return;
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final ids = widget.sources.keys.toList();
      if (choices.isEmpty) {
        intent = {
          'operation': widget.operation,
          'preservation': 'preserve',
          if (widget.operation == 'split')
            'split': splitRule(
              rule,
              mode,
              rule == 'duration' ? duration : ranges,
            ),
        };
        choices = await widget.model.exportChoices(ids, intent);
        choice = 0;
      } else if (plans.isEmpty) {
        final preview = await widget.model.preview(
          ids,
          choices[choice],
          intent: intent,
        );
        final count = preview.fold<int>(
          0,
          (n, item) => n + (item['result']['plans'] as List).length,
        );
        if (count > 100 || count == 0) {
          throw StateError('本批共 $count 个输出，每批支持 1 至 100 个。请调整规则或减少素材。');
        }
        plans = preview;
        requestId = 'desktop-export-${DateTime.now().microsecondsSinceEpoch}';
      } else {
        await widget.model.submitPlans(
          plans,
          widget.directory,
          requestId: requestId,
        );
        if (mounted) Navigator.pop(context, true);
      }
    } catch (e) {
      error = e.toString();
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  String presetLabel(dynamic id) => switch (id) {
    'auto' => '自动',
    'quality' => '画质优先',
    'balanced' => '均衡',
    'small' => '体积优先',
    'lossless' => '无损',
    _ => id.toString(),
  };

  String parameters(Map p) => switch (p['mode']) {
    'remux' => '直接转封装',
    'transcode' => '视频转码',
    'audio' => "${p['audio']['codec']} · ${p['audio']['sample_rate']} Hz",
    'image' => p['lossless'] == true ? '无损编码' : '有损编码',
    _ => p['mode'].toString(),
  };
  String interval(dynamic r) =>
      '${r['start_us'] / 1000000}–${r['end_us'] / 1000000} 秒';
  @override
  Widget build(BuildContext context) {
    final split = widget.operation == 'split';
    return PopScope(
      canPop: !busy,
      child: AlertDialog(
        title: Text(
          plans.isNotEmpty
              ? '方案预览 · $outputCount 个输出'
              : split
              ? '视频分段'
              : '格式转换',
        ),
        content: SizedBox(
          width: 520,
          child: SingleChildScrollView(
            child: Column(
              mainAxisSize: MainAxisSize.min,
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                if (split && choices.isEmpty) ...[
                  DropdownButton<String>(
                    value: rule,
                    items: const [
                      DropdownMenuItem(value: 'duration', child: Text('按固定时长')),
                      DropdownMenuItem(value: 'ranges', child: Text('按指定区间')),
                      DropdownMenuItem(value: 'chapters', child: Text('按章节')),
                    ],
                    onChanged: busy ? null : (v) => setState(() => rule = v!),
                  ),
                  if (rule != 'chapters')
                    TextFormField(
                      key: ValueKey(rule),
                      initialValue: rule == 'duration' ? duration : ranges,
                      enabled: !busy,
                      maxLines: rule == 'duration' ? 1 : 4,
                      decoration: InputDecoration(
                        labelText: rule == 'duration'
                            ? '每段时长（秒）'
                            : '每行一个起止区间（秒），例如 10.25:30',
                      ),
                      onChanged: (v) {
                        if (rule == 'duration') {
                          duration = v;
                        } else {
                          ranges = v;
                        }
                      },
                    ),
                  DropdownButton<String>(
                    value: mode,
                    items: const [
                      DropdownMenuItem(value: 'accurate', child: Text('精确切分')),
                      DropdownMenuItem(value: 'fast', child: Text('按关键帧快速切分')),
                    ],
                    onChanged: busy ? null : (v) => setState(() => mode = v!),
                  ),
                ],
                if (choices.isNotEmpty && plans.isEmpty)
                  DropdownButton<int>(
                    value: choice,
                    isExpanded: true,
                    items: [
                      for (var i = 0; i < choices.length; i++)
                        DropdownMenuItem(
                          value: i,
                          child: Text(
                            '${choices[i]['container'].toString().toUpperCase()} · ${presetLabel(choices[i]['preset'])}',
                          ),
                        ),
                    ],
                    onChanged: busy ? null : (v) => setState(() => choice = v!),
                  ),
                if (plans.isNotEmpty) ...[
                  SelectableText('输出目录：${widget.directory}'),
                  for (final item in plans) ...[
                    const Divider(),
                    SelectableText(widget.sources[item['analysis_id']]!),
                    for (final p in item['result']['plans']) ...[
                      Text(
                        '${p['output']['container'].toString().toUpperCase()} · ${parameters(p['parameters'])}',
                      ),
                      if (p['segment'] case final Map seg)
                        Text(
                          '第 ${seg['index']} 段 ${seg['title'] ?? ''}\n请求 ${interval(seg['requested'])}　实际 ${interval(seg['actual'])}',
                        ),
                    ],
                  ],
                ],
                if (busy) const LinearProgressIndicator(),
                if (error != null) SelectableText(error!),
              ],
            ),
          ),
        ),
        actions: [
          TextButton(
            onPressed: busy ? null : () => Navigator.pop(context),
            child: const Text('取消'),
          ),
          if (plans.isNotEmpty || (split && choices.isNotEmpty))
            TextButton(
              onPressed: busy
                  ? null
                  : () => setState(() {
                      if (plans.isNotEmpty) {
                        plans = [];
                      } else {
                        choices = [];
                      }
                      error = null;
                    }),
              child: const Text('返回修改'),
            ),
          FilledButton(
            onPressed: busy ? null : advance,
            child: Text(
              plans.isNotEmpty
                  ? '确认加入队列'
                  : choices.isEmpty
                  ? '查询可用格式'
                  : '预览方案',
            ),
          ),
        ],
      ),
    );
  }
}
