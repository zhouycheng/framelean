import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:framelean/engine_gateway.dart';
import 'package:framelean/export_dialog.dart';
import 'package:framelean/processing_model.dart';

class PreviewGateway extends EngineGateway {
  Map<String, dynamic>? submission;
  @override
  Future<Map<String, dynamic>> call(
    String name, [
    Map<String, dynamic>? body,
  ]) async {
    final format = {'preset': 'balanced', 'container': 'mp4'};
    if (name == 'options') {
      return {
        'available_choices': [format],
      };
    }
    if (name == 'plan') {
      return {
        'items': [
          {
            'analysis_id': 'a',
            'result': {
              'intent': body!['intent'],
              'selection': format,
              'plan_set_digest': 'verified',
              'plans': [
                {
                  'output': {'container': 'mp4'},
                  'parameters': {'mode': 'remux'},
                  'segment': {
                    'index': 1,
                    'requested': {'start_us': 0, 'end_us': 1500000},
                    'actual': {'start_us': 0, 'end_us': 1000000},
                  },
                },
              ],
            },
          },
        ],
      };
    }
    expect(name, 'execute');
    submission = body;
    return {'accepted': true};
  }
}

void main() {
  test('指定区间保留微秒精度并拒绝无效边界', () {
    final rule = splitRule('ranges', 'accurate', '0.000001:1\n2:3.25');
    expect(rule['ranges'], [
      {'start_us': 1, 'end_us': 1000000},
      {'start_us': 2000000, 'end_us': 3250000},
    ]);
    for (final input in ['2:1', '0:0', '2', '0:1.0000001', '-1:0']) {
      expect(
        () => splitRule('ranges', 'accurate', input),
        throwsFormatException,
      );
    }
    expect(() => splitRule('duration', 'fast', '0'), throwsFormatException);
  });
  testWidgets('核对实际边界后才提交预览对应的方案', (tester) async {
    final gateway = PreviewGateway();
    final model = ProcessingModel(gateway);
    addTearDown(model.dispose);
    await tester.pumpWidget(
      MaterialApp(
        home: Builder(
          builder: (context) => TextButton(
            onPressed: () => showDialog<bool>(
              context: context,
              builder: (_) => ExportDialog(
                model: model,
                sources: const {'a': '/sample.mp4'},
                operation: 'split',
                directory: '/out',
              ),
            ),
            child: const Text('分段'),
          ),
        ),
      ),
    );
    Future<void> tap(String text) async {
      await tester.tap(find.text(text));
      await tester.pumpAndSettle();
    }

    await tap('分段');
    await tap('查询可用格式');
    await tap('预览方案');
    expect(find.textContaining('请求 0.0–1.5 秒　实际 0.0–1.0 秒'), findsOneWidget);
    expect(gateway.submission, isNull);
    await tap('确认加入队列');
    expect(
      gateway.submission!['items'].single['expected_plan_set_digest'],
      'verified',
    );
    expect(find.byType(ExportDialog), findsNothing);
  });
}
