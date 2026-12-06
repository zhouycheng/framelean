import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/foundation.dart';

import 'engine_gateway.dart';

enum MetadataPolicy {
  compatible('compatible', '兼容模式'),
  strict('preserve', '严格保留');

  const MetadataPolicy(this.preservation, this.label);
  final String preservation, label;
}

enum HdrMode {
  defaults('按文件默认处理'),
  preserve('保留 HDR 基础层'),
  sdr('转为 SDR');

  const HdrMode(this.label);
  final String label;
}

enum VideoEncoder {
  software('软件编码'),
  auto('自动选择，可回退到软件'),
  videotoolbox('仅 VideoToolbox');

  const VideoEncoder(this.label);
  final String label;
}

class ProcessingModel extends ChangeNotifier {
  ProcessingModel(this.gateway);
  final EngineGateway gateway;
  Timer? _poll;
  Future<void>? _refresh;
  bool _stopping = false;
  String? _connectionError;
  List<String> submittedTaskIds = [];
  String? _pendingBody, _pendingKey;
  Map<String, dynamic> snapshot = {};
  final Map<String, Map<String, dynamic>> choices = {};
  MetadataPolicy _policy = MetadataPolicy.compatible;
  MetadataPolicy get policy => _policy;
  HdrMode _hdr = HdrMode.defaults;
  VideoEncoder _encoder = VideoEncoder.software;
  HdrMode get hdr => _hdr;
  VideoEncoder get encoder => _encoder;
  Map<String, String> get _video => {
    if (hdr != HdrMode.defaults) 'hdr': hdr.name,
    // The CLI defaults to software. Explicit video flags reject audio and images.
    if (encoder != VideoEncoder.software || hdr != HdrMode.defaults)
      'encoder': encoder.name,
  };
  Map<String, String> get _compression => {
    'operation': 'compress',
    'preservation': policy.preservation,
    ..._video,
  };

  Future<void> selectPolicy(MetadataPolicy value) =>
      selectVideo(metadata: value);

  Future<void> selectVideo({
    MetadataPolicy? metadata,
    HdrMode? hdr,
    VideoEncoder? encoder,
  }) async {
    if (submitting || _disposed) return;
    _policy = metadata ?? _policy;
    _hdr = hdr ?? _hdr;
    _encoder = encoder ?? _encoder;
    choices.clear();
    notifyListeners();
    await refresh();
  }

  static String encodingNotice(Map attempt) {
    final checks = attempt['validation_json']?['checks'] as List? ?? [];
    final report = checks
        .where((c) => c['rule'] == 'encoding_report')
        .firstOrNull?['actual'];
    if (report == null) return '';
    return [
      if (report['encoder'] != null)
        '实际编码器 ${report['encoder']}${report['hardware_accelerated'] == true ? '（硬件）' : ''}',
      if (report['hdr']?['mode'] == 'preserve') '已保留 HDR 基础层',
      if (report['hdr']?['mode'] == 'sdr') '已转换为 SDR',
      if (report['fallback_reason'] == 'unsupported_output_format')
        '硬件编码不支持该输出格式，已改用软件编码（unsupported_output_format）'
      else if (report['fallback_reason'] != null)
        '已回退到软件编码，原因为 ${report['fallback_reason']}',
    ].join(' · ');
  }

  static String metadataNotice(Map? item) {
    final warnings =
        (item?['metadata_warnings'] ??
                item?['plan_json']?['metadata_warnings'] ??
                const [])
            as List;
    if (warnings.isEmpty) {
      return item?['metadata_pending'] == true
          ? '正在检查元数据，分析完成后会列出无法保留的项目。'
          : '';
    }
    return warnings
        .map((warning) {
          final track = '轨道 #${warning['track_index']}';
          final item = warning['item'] as String;
          final message = warning['message'] as String;
          if (message.contains(track) && message.contains(item)) return message;
          return '$track · $item　$message';
        })
        .join('\n');
  }

  String? error;
  String outputDirectory = '';
  bool connected = false, submitting = false, _disposed = false;

  dynamic analysisCursor, taskCursor;
  String? _capability;
  Timer? _retryOptions;
  List<Map<String, dynamic>> rows(String key) =>
      (snapshot[key] as List? ?? []).cast<Map<String, dynamic>>();
  bool get paused => snapshot['paused'] == true;
  bool get busy => snapshot['active'] != null;
  bool canProcess(String id) =>
      (choices[id]?['available_choices'] as List? ?? []).isNotEmpty;
  List<Map<String, dynamic>> presetsFor(Iterable<String> ids) {
    if (ids.isEmpty) return [];
    final presets = (choices[ids.first]?['presets'] as List? ?? [])
        .cast<Map<String, dynamic>>();
    return presets
        .where(
          (preset) => ids.every(
            (id) => (choices[id]?['available_choices'] as List? ?? []).any(
              (choice) => choice['preset'] == preset['id'],
            ),
          ),
        )
        .toList();
  }

  String unavailableReason(String id) {
    final diagnostics = choices[id]?['diagnostics'] as List? ?? [];
    return diagnostics.isEmpty
        ? '正在查询可用方案'
        : diagnostics.map((d) => d['message']).join('\n');
  }

  void start() => unawaited(_observe());

  Future<void> _observe() async {
    await refresh(poll: true);
    if (!_disposed && !_stopping) {
      _poll = Timer(Duration(milliseconds: busy ? 400 : 1500), _observe);
    }
  }

  void _applySnapshot(Map<String, dynamic> value) {
    snapshot.addAll(value);
    final capability =
        value['health']?['capabilities']?['capability_digest'] as String?;
    if (capability != _capability) {
      choices.clear();
      _capability = capability;
    }
    if (value['lifecycle'] == 'degraded') {
      error = '${value['health']?['error']?['message'] ?? '后台组件不可用'}';
    }
  }

  Future<void> refresh({bool poll = false}) async {
    while (_refresh != null) {
      await _refresh;
      if (poll) return;
    }
    if (_disposed || _stopping) return;
    _refresh = _readState(poll);
    try {
      await _refresh;
    } finally {
      _refresh = null;
    }
  }

  Future<void> _readState(bool poll) async {
    try {
      final state = await gateway.call('snapshot');
      if (_disposed || _stopping) return;
      if (state['instance_id'] == snapshot['instance_id'] &&
          (state['seq'] ?? 0) < (snapshot['seq'] ?? 0)) {
        return;
      }
      final changed =
          !connected ||
          state['active']?['id'] != snapshot['active']?['id'] ||
          state['instance_id'] != snapshot['instance_id'] ||
          state['revision'] != snapshot['revision'] ||
          state['lifecycle'] != snapshot['lifecycle'];
      if (error == _connectionError) error = null;
      _connectionError = null;
      connected = true;
      _applySnapshot(state);
      if (state['lifecycle'] == 'ready' && (!poll || changed)) {
        await loadTasks();
        if (!_disposed && !_stopping) await loadAnalyses();
      }
    } catch (e) {
      connected = false;
      error = _connectionError = '$e';
    } finally {
      if (!_disposed) notifyListeners();
    }
  }

  Future<void> loadAnalyses({bool more = false}) async {
    final value = await gateway.call('analyses', {
      if (more) 'cursor': analysisCursor,
    });
    if (_disposed) return;
    final items = (value['items'] as List).cast<Map<String, dynamic>>();
    snapshot['analyses'] = more ? [...rows('analyses'), ...items] : items;
    analysisCursor = value['next_cursor'];
    final missing = items
        .where(
          (a) => a['status'] == 'succeeded' && !choices.containsKey(a['id']),
        )
        .map((a) => a['id'])
        .toList();
    if (missing.isNotEmpty) {
      final requested = _compression;
      final result = await gateway.call('options', {
        'analysis_ids': missing,
        'intent': requested,
      });
      if (_disposed || !mapEquals(requested, _compression)) return;
      for (final item in result['items'] as List) {
        if (item['error']?['code'] == 'query_busy') {
          _retryOptions?.cancel();
          _retryOptions = Timer(const Duration(seconds: 1), refresh);
          continue;
        }
        choices[item['analysis_id'] as String] = item['result'] != null
            ? (item['result'] as Map).cast<String, dynamic>()
            : {
                'available_choices': [],
                'diagnostics': [item['error']],
              };
      }
    }
    if (!_disposed) notifyListeners();
  }

  Future<void> loadTasks({bool more = false}) async {
    final value = await gateway.call('tasks', {if (more) 'cursor': taskCursor});
    if (_disposed) return;
    final attempts = (value['attempts'] as List).cast<Map<String, dynamic>>();
    final successful = {
      for (final attempt in attempts)
        if (attempt['status'] == 'succeeded') attempt['id'],
    };
    // tasks returns the latest attempt per task. Detail history can contain older artifacts.
    for (final key in ['tasks', 'attempts', 'outputs']) {
      final source = key == 'tasks' ? 'items' : key;
      final items = (value[source] as List).cast<Map<String, dynamic>>();
      snapshot[key] = [
        if (more) ...rows(key),
        for (final item in items)
          if (key != 'outputs' ||
              (successful.contains(item['attempt_id']) &&
                  item['status'] == 'succeeded' &&
                  item['final_path'] is String))
            item,
      ];
    }
    taskCursor = value['next_cursor'];
    notifyListeners();
  }

  Future<void> loadMore(String kind) async {
    try {
      if (kind == 'analyses') {
        await loadAnalyses(more: true);
      } else {
        await loadTasks(more: true);
      }
    } catch (e) {
      error = '$e';
      if (!_disposed) notifyListeners();
    }
  }

  Future<void> command(
    String name,
    Map<String, dynamic> body, {
    void Function(Map<String, dynamic>)? onReceipt,
  }) async {
    if (submitting || _stopping) return;
    submitting = true;
    error = null;
    notifyListeners();
    try {
      final receipt = await gateway.call(name, body);
      onReceipt?.call(receipt);
      await refresh();
    } catch (e) {
      error = '$e';
    } finally {
      submitting = false;
      if (!_disposed) notifyListeners();
    }
  }

  // Replaying the original CLI key binds --auto to the reviewed analysis.
  final _reviews = <String, String>{};
  bool canApplyAdvice(String id) => _reviews.containsKey(id);

  Future<void> applyAdvice(String id) async {
    if (submitting || _stopping) return;
    submittedTaskIds = [];
    final row = rows('analyses').where((a) => a['id'] == id).firstOrNull;
    final ranges = row?['media_json']?['advice']?['ranges'];
    if (!canApplyAdvice(id) ||
        row?['status'] != 'succeeded' ||
        ranges is! List ||
        ranges.isEmpty ||
        outputDirectory.isEmpty) {
      error = '请在本次会话中分析一个视频，确认分段建议并选择输出目录';
      notifyListeners();
      return;
    }
    await command(
      'analyze',
      {
        'request_id': _reviews[id],
        'inputs': [row!['input']],
        'profile': row['analysis_profile'],
        'output_directory': outputDirectory,
      },
      onReceipt: (receipt) {
        final ids = List<String>.from(receipt['task_ids'] ?? []);
        if (receipt['items']?.single['id'] != id ||
            ids.length != ranges.length ||
            ids.toSet().length != ids.length ||
            ids.any((id) => id.isEmpty)) {
          throw const FormatException('分段回执与已确认的建议不匹配');
        }
        submittedTaskIds = ids;
        _reviews.remove(id);
      },
    );
  }

  Future<void> analyze(List<String> paths, {String profile = 'basic'}) async {
    if (paths.isEmpty) return;
    if (profile == 'advice' || profile == 'advice_ai') {
      if (paths.length != 1) {
        error = '请一次选择一个视频获取分段建议';
        notifyListeners();
        return;
      }
      final key = 'desktop-advice-${DateTime.now().microsecondsSinceEpoch}';
      await command(
        'analyze',
        {'inputs': paths, 'profile': profile, 'request_id': key},
        onReceipt: (receipt) {
          _reviews[receipt['analysis_ids'].single as String] = key;
        },
      );
      return;
    }
    if (outputDirectory.isEmpty) {
      outputDirectory = File(paths.first).parent.path;
    }
    await command('analyze', {'inputs': paths, 'profile': profile});
  }

  Future<void> enqueue(
    List<String> ids, {
    String? preset,
    String? targetMb,
    int? maxHeight,
  }) async {
    if (submitting || _stopping) return;
    submittedTaskIds = [];
    final sources = {
      for (final row in rows('analyses')) row['id']: row['input'] as String,
    };
    if (preset != null && !presetsFor(ids).any((p) => p['id'] == preset)) {
      error = '所选预设已不可用，请重新选择';
      notifyListeners();
      return;
    }
    if (ids.any((id) => !sources.containsKey(id))) {
      error = '素材已更新，请重新选择';
      notifyListeners();
      return;
    }
    await compressPaths(
      [for (final id in ids) sources[id]!],
      preset: preset,
      targetMb: targetMb,
      maxHeight: maxHeight,
      budgetAnalysisId: ids.length == 1 ? ids.single : null,
    );
  }

  Future<void> compressPaths(
    List<String> paths, {
    String? preset,
    String? targetMb,
    int? maxHeight,
    String? requestId,
    String? budgetAnalysisId,
  }) async {
    if (paths.isEmpty || submitting || _stopping) return;
    submitting = true;
    submittedTaskIds = [];
    error = null;
    notifyListeners();
    try {
      final body = <String, dynamic>{
        'inputs': paths,
        'metadata': policy.name,
        ..._video,
        'output_directory': outputDirectory,
        'preset': ?preset,
        'max_height': ?maxHeight,
      };
      if (targetMb != null) {
        final parts = RegExp(r'^(\d+)(?:\.(\d{1,6}))?$')
            .firstMatch(targetMb.trim());
        final bytes = parts == null
            ? null
            : int.tryParse('${parts[1]}${(parts[2] ?? '').padRight(6, '0')}');
        if (bytes == null || bytes <= 0) {
          throw const FormatException('请输入大于零的 MB 数值，最多保留六位小数');
        }
        body['target_bytes'] = bytes;
        if (budgetAnalysisId != null) {
          await exportChoices(
            [budgetAnalysisId],
            {..._compression, 'target_bytes': bytes, 'max_height': ?maxHeight},
          );
        }
      }
      // Reuse the key if a submission lost its reply and the user repeats it.
      final payload = jsonEncode(body);
      if (_pendingBody == payload) requestId ??= _pendingKey;
      requestId ??= 'desktop-compress-${DateTime.now().microsecondsSinceEpoch}';
      _pendingBody = payload;
      _pendingKey = requestId;
      final receipt = await gateway.call('compress', {
        ...body,
        'request_id': requestId,
      });
      final failures = receipt['failures'] as List? ?? [];
      final ids = List<String>.from(receipt['task_ids']);
      if (ids.toSet().length != ids.length ||
          ids.any((id) => id.isEmpty) ||
          ids.length + failures.length != paths.length) {
        throw const FormatException('压缩回执与所选文件数量不匹配');
      }
      submittedTaskIds = ids;
      _pendingBody = _pendingKey = null;
      if (failures.isNotEmpty) {
        error = failures.map((f) => "${f['input']}：${f['reason']}").join('\n');
      }
      await refresh();
    } catch (e) {
      error = '$e';
    } finally {
      submitting = false;
      if (!_disposed) notifyListeners();
    }
  }

  Future<List<Map<String, dynamic>>> exportChoices(
    List<String> ids,
    Map<String, dynamic> intent,
  ) async {
    final options = await gateway.call('options', {
      'analysis_ids': ids,
      'intent': intent,
    });
    final choices = (options['available_choices'] as List)
        .cast<Map<String, dynamic>>();
    if (choices.isEmpty) {
      for (final item in options['items']) {
        final diagnostics = item['result']?['diagnostics'] as List?;
        final message =
            item['error']?['message'] ?? diagnostics?.firstOrNull?['message'];
        if (message != null) throw StateError(message.toString());
      }
      throw StateError('所选媒体没有共同可用的输出格式');
    }
    return choices;
  }

  Future<List<Map<String, dynamic>>> preview(
    List<String> ids,
    Map<String, dynamic> selection, {
    Map<String, dynamic>? intent,
  }) async {
    final response = await gateway.call('plan', {
      'analysis_ids': ids,
      'selection': selection,
      'intent': ?intent,
    });
    final items = (response['items'] as List).cast<Map<String, dynamic>>();
    for (final item in items) {
      if (item['error'] != null) {
        throw StateError('${item['error']['message']}');
      }
    }
    return items;
  }

  Future<Map<String, dynamic>> submitPlans(
    List<Map<String, dynamic>> planned,
    String directory, {
    String? requestId,
  }) async {
    return gateway.call('execute', {
      'request_id': ?requestId,
      'output_directory': directory,
      'items': [
        for (final item in planned)
          {
            'analysis_id': item['analysis_id'],
            'intent': item['result']['intent'],
            'selection': item['result']['selection'],
            'expected_plan_set_digest': item['result']['plan_set_digest'],
          },
      ],
    });
  }

  void setOutput(String path) {
    outputDirectory = path;
    notifyListeners();
  }

  Future<void> shutdown() async {
    _stopping = true;
    _poll?.cancel();
    await _refresh;
    try {
      await gateway.call('shutdown');
    } catch (_) {
      _stopping = false;
      if (!_disposed) start();
      rethrow;
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _retryOptions?.cancel();
    _poll?.cancel();
    super.dispose();
  }
}
