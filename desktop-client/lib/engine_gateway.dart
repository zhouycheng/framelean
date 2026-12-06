import 'dart:async';
import 'dart:convert';
import 'dart:io';

/// The bundled CLI owns Worker discovery, startup and protocol negotiation.
class EngineGateway {
  String get executable {
    final engine = Platform.environment['FRAMELEAN_ENGINE'];
    final app = File(Platform.resolvedExecutable).parent;
    final runtime = engine != null
        ? File(engine).parent.path
        : Platform.isMacOS
        ? '${app.parent.path}/Resources/runtime'
        : '${app.path}/runtime';
    return '$runtime/framelean${Platform.isWindows ? '.exe' : ''}';
  }

  static String _seconds(int us) =>
      '${us ~/ 1000000}.${(us % 1000000).toString().padLeft(6, '0')}';

  List<String> _arguments(String name, Map<String, dynamic> body) {
    List<String> video(Map intent) => [
      if (intent['hdr'] != null) ...['--hdr', intent['hdr']],
      if (intent['encoder'] != null) ...['--encoder', intent['encoder']],
    ];
    switch (name) {
      case 'snapshot':
        return ['queue', 'status'];
      case 'shutdown':
        return ['worker', 'stop'];
      case 'analyses':
      case 'tasks':
        return [
          name,
          '--limit',
          '100',
          if (body['cursor'] != null) ...['--cursor', '${body['cursor']}'],
        ];
      case 'task':
      case 'reconcile':
        return [
          'task',
          body['task_id'],
          if (name == 'reconcile') '--reconcile',
        ];
      case 'cancel':
        if (body['analysis_id'] != null) {
          return ['cancel', '--analysis-id', body['analysis_id']];
        }
        return ['cancel', '--attempt-id', body['attempt_id']];
      case 'retry':
        return ['retry', body['task_id']];
      case 'queue/top':
        return ['queue', 'top', body['task_id']];
      case 'queue/pause':
      case 'queue/resume':
        return name.split('/');
      case 'analyze':
        if (body['profile'] == 'advice' || body['profile'] == 'advice_ai') {
          final path = List<String>.from(body['inputs']).single;
          return [
            'analyze',
            path,
            '--advice',
            if (body['profile'] == 'advice_ai') '--ai',
            if (body['output_directory'] != null) ...[
              '--auto',
              '--output',
              body['output_directory'],
            ],
          ];
        }
        return [
          'analyze',
          '--profile',
          body['profile'],
          ...List<String>.from(body['inputs']),
        ];
      case 'compress':
        return [
          'compress',
          '--async',
          ...List<String>.from(body['inputs']),
          '--output',
          body['output_directory'],
          if (body['metadata'] != null) ...['--metadata', body['metadata']],
          ...video(body),
          if (body['preset'] != null) ...['--preset', body['preset']],
          if (body['target_bytes'] != null) ...[
            '--target-size',
            '${body['target_bytes']}B',
          ],
          if (body['max_height'] != null) ...[
            '--max-height',
            '${body['max_height']}',
          ],
        ];
      case 'execute':
        return ['execute', '--stdin'];
      case 'options':
      case 'plan':
        final intent = body['intent'];
        final selection = body['selection'];
        final split = intent?['split'];
        return [
          name,
          ...List<String>.from(body['analysis_ids']),
          if (intent != null) ...['--operation', intent['operation']],
          if (intent?['operation'] == 'compress') ...video(intent),
          if (intent?['operation'] == 'compress' &&
              intent['preservation'] != null) ...[
            '--metadata',
            intent['preservation'] == 'preserve'
                ? 'strict'
                : intent['preservation'],
          ],
          if (selection != null) ...['--format', selection['container']],
          if (selection?['preset'] != null) ...[
            '--preset',
            selection['preset'],
          ],
          if (intent?['target_bytes'] != null) ...[
            '--target-size',
            '${intent['target_bytes']}B',
          ],
          if (intent?['max_height'] != null) ...[
            '--max-height',
            '${intent['max_height']}',
          ],
          if (split != null) ...['--mode', split['mode']],
          if (split?['rule'] == 'duration') ...[
            '--duration',
            _seconds(split['duration_us']),
          ],
          if (split?['rule'] == 'chapters') '--chapters',
          if (split?['rule'] == 'ranges')
            for (final range in split['ranges']) ...[
              '--range',
              '${_seconds(range['start_us'])}:${_seconds(range['end_us'])}',
            ],
        ];
      default:
        throw ArgumentError.value(name, 'command');
    }
  }

  Future<ProcessResult> run(List<String> args, String? input) async {
    final process = await Process.start(executable, args);
    if (input != null) process.stdin.add(utf8.encode(input));
    final (
      code,
      stdout,
      stderr,
      _,
    ) = await (
      process.exitCode,
      process.stdout.transform(utf8.decoder).join(),
      process.stderr.transform(const Utf8Decoder(allowMalformed: true)).join(),
      process.stdin.close(),
    ).wait.timeout(
      const Duration(seconds: 90),
      onTimeout: () {
        process.kill();
        throw TimeoutException('CLI 响应超时');
      },
    );
    return ProcessResult(process.pid, code, stdout, stderr);
  }

  Future<Map<String, dynamic>> call(
    String name, [
    Map<String, dynamic>? body,
  ]) async {
    final args = [
      '--json',
      if (body?['request_id'] != null) ...[
        '--request-id',
        body!['request_id'] as String,
      ],
      ..._arguments(name, body ?? {}),
    ];
    final result = await run(
      args,
      name == 'execute'
          ? jsonEncode({
              'items': body!['items'],
              'output_directory': body['output_directory'],
            })
          : null,
    );
    if ((result.stdout as String).trim().isEmpty) {
      throw StateError('CLI 未返回结果 (${result.exitCode})：${result.stderr}');
    }
    final value = jsonDecode(result.stdout as String) as Map<String, dynamic>;
    final error = value['error'];
    if (error != null) {
      final reasons = <String>{
        for (final item in error['details']?['items'] as List? ?? [])
          for (final diagnostic
              in item['result']?['diagnostics'] as List? ?? [])
            if (diagnostic['message'] is String) diagnostic['message'],
      };
      throw StateError(
        ['${error['message']} (${error['code']})', ...reasons].join('\n'),
      );
    }
    // A failed or canceled item still has a usable history or batch receipt.
    if (result.exitCode != 0 &&
        ![4, 5].contains(result.exitCode) &&
        value['lifecycle'] != 'degraded') {
      throw StateError('CLI 请求失败 (${result.exitCode})');
    }
    return value;
  }
}
