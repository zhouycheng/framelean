import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:framelean/engine_gateway.dart';
import 'package:framelean/processing_model.dart';

class FakeGateway extends EngineGateway {
  bool offline = false;
  Map<String, dynamic> state = {
    'instance_id': 'a',
    'seq': 4,
    'lifecycle': 'ready',
    'paused': true,
  };
  String status = 'queued';
  Map<String, dynamic>? submitted;
  @override
  Future<Map<String, dynamic>> call(
    String name, [
    Map<String, dynamic>? body,
  ]) async {
    if (offline) throw const SocketException('offline');
    if (name == 'snapshot') return state;
    if (name == 'analyses') {
      return {
        'items': [
          {'id': 'supported', 'input': '/clip.mov', 'status': 'succeeded'},
          {'id': 'hdr', 'input': '/hdr.mov', 'status': 'succeeded'},
        ],
      };
    }
    if (name == 'options') {
      expect(body?['format'], isNull);
      final strict = body?['intent']?['preservation'] == 'preserve';
      final choices = [
        {'preset': 'balanced', 'container': 'mp4'},
        {'preset': 'quality', 'container': 'mp4'},
        {'preset': 'small', 'container': 'mp4'},
      ];
      final presets = [
        {'id': 'balanced', 'label': '均衡'},
        {'id': 'quality', 'label': '画质优先'},
        {'id': 'small', 'label': '体积优先'},
      ];
      return {
        'available_choices': choices,
        'default_selection': choices.first,
        'presets': presets,
        'items': [
          {
            'analysis_id': 'supported',
            'result': {
              'available_choices': strict ? [] : choices,
              'presets': presets,
              if (strict)
                'diagnostics': [
                  {
                    'code': 'metadata_loss_required',
                    'message': '严格保留无法移除 mett',
                  },
                ]
              else
                'metadata_warnings': [
                  {
                    'track_index': 0,
                    'item': 'mett',
                    'message': '成品将缺少按时间记录的附加信息',
                  },
                ],
            },
          },
          {
            'analysis_id': 'hdr',
            'result': {
              'available_choices': [],
              'diagnostics': [
                {'message': 'HDR 处理链尚未接通'},
              ],
            },
          },
        ],
      };
    }
    if (name == 'compress') {
      submitted = body;
      return {
        'task_ids': ['t'],
      };
    }
    if (name == 'tasks') {
      return {
        'items': [
          {'id': 't'},
        ],
        'attempts': [
          {'id': 'e', 'status': status},
        ],
        'outputs': [],
      };
    }
    throw StateError('Unexpected command $name');
  }
}

class ReceiptGateway extends EngineGateway {
  final calls = <List<String>>[];
  bool loseReply = true;

  @override
  Future<ProcessResult> run(List<String> args, String? input) async {
    calls.add(args);
    ProcessResult reply(Map value, [int code = 0]) =>
        ProcessResult(1, code, jsonEncode(value), 'progress');
    if (args.contains('retry')) {
      return reply({
        'error': {'code': 'task_active', 'message': '任务仍在执行'},
      }, 2);
    }
    if (args.contains('--async')) {
      if (loseReply) {
        loseReply = false;
        throw const SocketException('lost receipt');
      }
      return reply({
        'task_ids': ['t'],
        'failures': [
          {'input': '/broken.mov', 'reason': 'media_unreadable'},
        ],
      }, 4);
    }
    if (args.contains('tasks')) {
      return reply({
        'items': [
          {'id': 't'},
        ],
        'attempts': [
          {'id': 'new', 'task_id': 't', 'status': 'succeeded'},
        ],
        'outputs': [
          {'attempt_id': 'old', 'status': 'succeeded', 'final_path': '/old'},
          {'attempt_id': 'new', 'status': 'failed', 'final_path': '/failed'},
          {'attempt_id': 'new', 'status': 'succeeded', 'final_path': '/new'},
        ],
      });
    }
    if (args.contains('analyses')) return reply({'items': []}, 5);
    return reply({'lifecycle': 'ready'});
  }
}

void main() {
  test(
    'video flags stay in compression and advice never implicitly executes',
    () async {
      final gateway = ReceiptGateway();
      for (final command in ['plan', 'options']) {
        await gateway.call(command, {
          'analysis_ids': ['id'],
          'intent': {
            'operation': 'compress',
            'hdr': 'preserve',
            'encoder': 'auto',
          },
        });
        expect(
          gateway.calls.last,
          containsAllInOrder(['--hdr', 'preserve', '--encoder', 'auto']),
        );
        await gateway.call(command, {
          'analysis_ids': ['id'],
          'intent': {
            'operation': 'split',
            'hdr': 'sdr',
            'encoder': 'videotoolbox',
          },
        });
        expect(gateway.calls.last, isNot(contains('--encoder')));
        expect(gateway.calls.last, isNot(contains('--hdr')));
      }
      final model = ProcessingModel(gateway)..setOutput('/out');
      addTearDown(model.dispose);
      await model.analyze(['/a', '/b'], profile: 'advice_ai');
      expect(model.error, contains('一个视频'));
      await model.applyAdvice('old');
      expect(model.error, contains('本次会话'));
      expect(gateway.calls, hasLength(4));
      await gateway.call('analyze', {
        'inputs': ['/a b'],
        'profile': 'advice_ai',
      });
      expect(gateway.calls.last, [
        '--json',
        'analyze',
        '/a b',
        '--advice',
        '--ai',
      ]);
      await gateway.call('analyze', {
        'inputs': ['/a b'],
        'profile': 'advice',
        'output_directory': '/dir',
      });
      expect(gateway.calls.last, [
        '--json',
        'analyze',
        '/a b',
        '--advice',
        '--auto',
        '--output',
        '/dir',
      ]);
      await gateway.call('cancel', {'analysis_id': 'a'});
      expect(gateway.calls.last, ['--json', 'cancel', '--analysis-id', 'a']);
    },
  );
  test(
    'policy refreshes file-specific choices and preserves explicit intents',
    () async {
      final model = ProcessingModel(FakeGateway());
      addTearDown(model.dispose);
      await model.refresh();
      expect(model.policy, MetadataPolicy.compatible);
      final notice = ProcessingModel.metadataNotice(model.choices['supported']);
      expect(notice, contains('轨道 #0 · mett'));
      expect(notice, contains('按时间记录'));
      expect(ProcessingModel.metadataNotice(model.choices['hdr']), isEmpty);
      expect(
        ProcessingModel.metadataNotice({
          'plan_json': model.choices['supported'],
        }),
        notice,
      );
      expect(
        ProcessingModel.metadataNotice({'metadata_pending': true}),
        contains('正在检查'),
      );
      await model.selectPolicy(MetadataPolicy.strict);
      expect(model.canProcess('supported'), isFalse);
      expect(model.unavailableReason('supported'), contains('严格保留'));
      expect(
        ProcessingModel.metadataNotice(model.choices['supported']),
        isEmpty,
      );
      final gateway = ReceiptGateway();
      await gateway.call('plan', {
        'analysis_ids': ['a'],
        'intent': {'operation': 'compress', 'preservation': 'preserve'},
      });
      expect(
        gateway.calls.single,
        containsAllInOrder(['--metadata', 'strict']),
      );
      await gateway.call('options', {
        'analysis_ids': ['a'],
        'intent': {'operation': 'convert', 'preservation': 'preserve'},
      });
      expect(gateway.calls.last, isNot(contains('--metadata')));
    },
  );

  test(
    'a rejected retry surfaces the CLI reason without resubmitting',
    () async {
      final gateway = ReceiptGateway();
      final model = ProcessingModel(gateway);
      addTearDown(model.dispose);
      await model.command('retry', {'task_id': 't'});
      expect(gateway.calls.single, ['--json', 'retry', 't']);
      expect(model.error, contains('任务仍在执行 (task_active)'));
      expect(model.submitting, isFalse);
    },
  );

  test('mixed compression shares presets across output containers', () {
    final model = ProcessingModel(FakeGateway());
    model.choices['video'] = {
      'presets': [
        {'id': 'balanced'},
      ],
      'available_choices': [
        {'preset': 'balanced', 'container': 'mp4'},
      ],
    };
    model.choices['audio'] = {
      'presets': [
        {'id': 'balanced'},
      ],
      'available_choices': [
        {'preset': 'balanced', 'container': 'm4a'},
      ],
    };
    expect(model.presetsFor(['video', 'audio']).single['id'], 'balanced');
    expect(model.presetsFor(['audio']).single['id'], 'balanced');
    model.dispose();
  });

  test(
    'valid preset selection is submitted and unavailable choice is blocked',
    () async {
      final gateway = FakeGateway();
      final model = ProcessingModel(gateway);
      await model.loadAnalyses();
      expect(model.presetsFor(['supported']).length, 3);
      expect(model.presetsFor(['supported', 'hdr']), isEmpty);
      await model.enqueue(['supported'], preset: 'quality');
      expect(gateway.submitted!['inputs'], ['/clip.mov']);
      expect(gateway.submitted!['preset'], 'quality');
      gateway.submitted = null;
      await model.enqueue(['supported'], preset: 'unknown');
      expect(gateway.submitted, isNull);
      expect(model.error, contains('预设已不可用'));
      model.dispose();
    },
  );
  test('v6 reconnect, stale progress, hidden unsupported choices and restart projection', () async {
    final gateway = FakeGateway();
    final model = ProcessingModel(gateway);
    await model.refresh();
    expect(model.rows('tasks').single['id'], 't');
    expect(model.paused, true);
    expect(model.canProcess('supported'), true);
    expect(model.canProcess('hdr'), false);
    expect(model.unavailableReason('hdr'), contains('HDR'));
    gateway.status = 'running';
    gateway.state = {
      ...gateway.state,
      'seq': 5,
      'revision': 2,
      'active': {
        'id': 'e',
        'event': {'state': 'succeeded', 'progress': 1.0},
      },
    };
    await model.refresh(poll: true);
    expect(model.rows('attempts').single['status'], 'running');
    expect(model.rows('outputs'), isEmpty);
    gateway.state = {...gateway.state, 'seq': 3, 'active': null};
    await model.refresh(poll: true);
    expect(model.snapshot['active']['id'], 'e');
    gateway.status = 'interrupted';
    gateway.state = {
      'instance_id': 'b',
      'seq': 1,
      'lifecycle': 'ready',
      'paused': true,
      'active': null,
    };
    gateway.offline = true;
    await model.refresh();
    expect(model.connected, isFalse);
    gateway.offline = false;
    await model.refresh(poll: true);
    expect(model.connected, isTrue);
    expect(model.error, isNull);
    expect(model.rows('attempts').single['status'], 'interrupted');
    expect(model.snapshot['active'], null);
    model.dispose();
  });
  test('lost reply reuses request key and partial receipts retain only current results', () async {
    final gateway = ReceiptGateway();
    final model = ProcessingModel(gateway)..setOutput('/out');
    addTearDown(model.dispose);
    Future<void> send() => model.compressPaths(
      ['/my clip.mov', '/broken.mov'],
      targetMb: '2.000001',
      maxHeight: 720,
    );
    await send();
    expect(model.error, contains('lost receipt'));
    await send();
    expect(gateway.calls[0], gateway.calls[1]);
    expect(gateway.calls.first, [
      '--json',
      '--request-id',
      isNotEmpty,
      'compress',
      '--async',
      '/my clip.mov',
      '/broken.mov',
      '--output',
      '/out',
      '--metadata',
      'compatible',
      '--target-size',
      '2000001B',
      '--max-height',
      '720',
    ]);
    expect(model.submittedTaskIds, ['t']);
    expect(model.error, contains('/broken.mov：media_unreadable'));
    expect(model.rows('outputs').single['final_path'], '/new');
  });
}
