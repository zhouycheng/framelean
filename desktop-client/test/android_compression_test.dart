import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:framelean/android_compression_page.dart';

void main() {
  testWidgets('恢复多个结果；保存和放弃仅作用于所选任务', (tester) async {
    const channel = MethodChannel('framelean/android-video');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    final tasks = [
      for (final id in ['a', 'b'])
        <String, dynamic>{
          'id': id,
          'name': '$id.mp4',
          'state': 'ready',
          'inputBytes': 1000,
          'outputBytes': 800,
        },
    ];
    final actions = <String>[];
    messenger.setMockMethodCallHandler(channel, (call) async {
      if (call.method == 'snapshot') return tasks;
      final id = call.arguments['id'];
      actions.add('${call.method} $id');
      if (call.method == 'save') {
        tasks.firstWhere((t) => t['id'] == id)['state'] = 'saved';
      }
      if (call.method == 'discard') tasks.removeWhere((t) => t['id'] == id);
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(channel, null));
    await tester.pumpWidget(const MaterialApp(home: AndroidCompressionPage()));
    await tester.pumpAndSettle();
    expect(find.text('待保存'), findsOneWidget);
    expect(find.text('保存到下载目录'), findsNWidgets(2));
    await tester.tap(find.text('保存到下载目录').first);
    await tester.pumpAndSettle();
    expect(find.text('打开结果'), findsOneWidget);
    await tester.tap(find.text('放弃'));
    await tester.pumpAndSettle();
    expect(find.text('b.mp4'), findsNWidgets(2));
    await tester.tap(find.text('确认放弃'));
    await tester.pumpAndSettle();
    expect(find.text('b.mp4'), findsNothing);
    expect(find.text('a.mp4'), findsOneWidget);
    expect(actions, ['save a', 'discard b']);
  });
}
