import 'dart:io';

import 'package:flutter/foundation.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:framelean/engine_gateway.dart';
import 'package:framelean/processing_model.dart';

void main() {
  final inputs = Platform.environment['FRAMELEAN_TEST_MIXED'];
  final policy = MetadataPolicy.values.byName(
    Platform.environment['FRAMELEAN_TEST_METADATA'] ?? 'compatible',
  );
  final strict = policy == MetadataPolicy.strict;
  const sei = 'H.26[45] User Data Unregistered SEI message';
  const losses = {
    '02-rotation.mp4': [(0, 'mett')],
    '03-phone-hdr.mov': [
      (2, 'mebx'),
      (3, 'mebx'),
      (4, 'mebx'),
      (0, 'DOVI configuration record'),
      (0, 'Dolby Vision RPU Data'),
      (0, 'Ambient viewing environment'),
      (0, sei),
    ],
    '04-mac-vfr.mov': [(0, sei)],
  };
  test(
    'seven ${policy.name} files share one Worker, survive reconnect and publish once',
    () async {
      final data = Platform.environment['FRAMELEAN_DATA_DIR']!;
      final runtime = Platform.environment['FRAMELEAN_RUNTIME_DIR']!;
      expect(Directory(data).existsSync(), isFalse, reason: 'Use fresh data');
      expect(
        Directory(runtime).existsSync(),
        isFalse,
        reason: 'Use a fresh runtime',
      );
      final parent = await Directory(data).parent.create(recursive: true);
      final output = await parent.createTemp('mixed-');
      final paths =
          Directory(inputs!)
              .listSync()
              .whereType<File>()
              .map((f) => f.resolveSymbolicLinksSync())
              .toList()
            ..sort();
      expect(paths, hasLength(7));
      final instances = <String>{};
      final phases = <String>{};
      final progressed = <String>{};
      final warningsDuringExecution = <String>{};
      ProcessingModel attach() {
        final model = ProcessingModel(EngineGateway());
        model.addListener(() {
          final snapshot = model.snapshot;
          if (snapshot['instance_id'] case final String id) instances.add(id);
          for (final row in model.rows('tasks')) {
            if ((row['metadata_warnings'] as List? ?? []).isNotEmpty &&
                model
                    .rows('attempts')
                    .any(
                      (a) =>
                          a['task_id'] == row['id'] && a['status'] == 'running',
                    )) {
              warningsDuringExecution.add(row['input']);
            }
          }
          final active = snapshot['active'];
          final event = active?['event'];
          if (event?['progress'] is num &&
              event['phase'] != null &&
              model.rows('attempts').any((a) => a['id'] == active['id'])) {
            progressed.add(active['id']);
            phases.add(event['phase']);
          }
        });
        return model..start();
      }

      var model = attach();
      Future<void> until(bool Function() done) async {
        final elapsed = Stopwatch()..start();
        while (!done()) {
          if (model.error != null ||
              elapsed.elapsed > const Duration(minutes: 8)) {
            fail(model.error ?? 'Timeout while waiting for the Worker');
          }
          await Future<void>.delayed(const Duration(milliseconds: 100));
        }
      }

      Map<String, dynamic> attempt(String id) =>
          model.rows('attempts').singleWhere((a) => a['task_id'] == id);
      try {
        await until(() => model.connected);
        await model.selectPolicy(policy);
        final affected = paths
            .where((p) => losses.containsKey(File(p).uri.pathSegments.last))
            .toList();
        await model.analyze(affected);
        await until(() => model.choices.length >= affected.length);
        final review = <String, String>{};
        for (final row in model.rows('analyses')) {
          final id = row['id'] as String;
          final input = row['input'] as String;
          expect(model.canProcess(id), !strict, reason: input);
          review[input] = strict
              ? model.unavailableReason(id)
              : ProcessingModel.metadataNotice(model.choices[id]);
          for (final (track, item)
              in losses[File(input).uri.pathSegments.last]!) {
            expect(review[input], contains('#$track'));
            expect(review[input], contains(item));
          }
        }
        expect(review, hasLength(affected.length));
        await model.command('queue/pause', {});
        expect(model.paused, isTrue);
        model.setOutput(output.path);
        Future<void> submit() => model.compressPaths(
          paths,
          targetMb: '2',
          maxHeight: 480,
          requestId: 'mixed-replay',
        );
        await submit();
        expect(model.error, isNull);
        final ids = model.submittedTaskIds;
        expect(ids.toSet(), hasLength(7));
        await submit();
        expect(model.submittedTaskIds, ids);
        expect(model.rows('tasks'), hasLength(7));
        for (final (index, id) in ids.indexed) {
          expect(
            model.rows('tasks').singleWhere((t) => t['id'] == id)['input'],
            paths[index],
          );
          expect(attempt(id)['status'], 'queued');
          final task = model.rows('tasks').singleWhere((t) => t['id'] == id);
          expect(task['metadata_pending'], isTrue);
          expect(task['intent_json']['preservation'], policy.preservation);
        }
        final canceled = attempt(ids.last)['id'];
        await model.command('cancel', {'attempt_id': canceled});
        expect(attempt(ids.last)['status'], 'canceled');
        await model.command('retry', {'task_id': ids.last});
        expect(model.error, isNull);
        expect(attempt(ids.last)['id'], isNot(canceled));
        final history = await model.gateway.call('task', {'task_id': ids.last});
        expect(history['attempt_count'], 2);
        expect(history['latest_attempt']['id'], attempt(ids.last)['id']);
        await model.command('queue/resume', {});
        await until(() => progressed.isNotEmpty);
        model.dispose();
        model = attach();
        await until(
          () =>
              model.rows('attempts').length == 7 &&
              model
                  .rows('attempts')
                  .every((a) => ['succeeded', 'failed'].contains(a['status'])),
        );
        expect(instances, hasLength(1));
        expect(phases, containsAll(['pass1', 'pass2']));
        expect(progressed, isNotEmpty);
        expect(
          model.rows('attempts').map((a) => a['id']),
          containsAll(progressed),
        );
        if (!strict) {
          expect(warningsDuringExecution, containsAll(affected));
        }
        model.dispose();
        model = attach();
        await until(() => model.rows('tasks').length == 7);
        expect(instances, hasLength(1));
        final published = <String>{};
        for (final (i, id) in ids.indexed) {
          final detail = await model.gateway.call('task', {'task_id': id});
          final current = detail['latest_attempt'];
          expect(detail['task']['input'], paths[i]);
          expect(current['id'], attempt(id)['id']);
          expect(current['status'], attempt(id)['status']);
          final artifacts = model
              .rows('outputs')
              .where((o) => o['attempt_id'] == current['id']);
          final name = File(paths[i]).uri.pathSegments.last;
          final expected = losses[name];
          final row = model.rows('tasks').singleWhere((t) => t['id'] == id);
          expect(row['metadata_pending'], isFalse);
          expect(row['metadata_warnings'], detail['metadata_warnings']);
          final notice = ProcessingModel.metadataNotice(row);
          if (expected == null || strict) expect(notice, isEmpty, reason: name);
          if ((strict && expected != null) || name == '03a-truncated.mp4') {
            expect(current['status'], 'failed', reason: name);
            expect(artifacts, isEmpty);
            expect(detail['outputs'], isEmpty);
            final error = current['error_json'];
            expect(error['message'], isNotEmpty);
            if (expected == null) {
              expect(error['code'], 'media_unreadable');
            } else {
              expect(error['code'], 'no_viable_plan');
              final diagnostics = error['details']['diagnostics'] as List;
              for (final (track, item) in expected) {
                expect(
                  diagnostics.any(
                    (d) =>
                        d['code'] == 'metadata_loss_required' &&
                        d['message'].toString().contains('#$track') &&
                        d['message'].toString().contains(item),
                  ),
                  isTrue,
                  reason: '$name #$track $item',
                );
              }
            }
            debugPrint(
              '$name $id ${current['id']} ${error['code']} ${error['message']}',
            );
          } else {
            expect(current['status'], 'succeeded', reason: name);
            if (expected != null) {
              expect(notice, review[paths[i]]);
              final warnings = row['metadata_warnings'] as List;
              expect(
                warnings.map((w) => (w['track_index'], w['item'])),
                unorderedEquals(expected),
              );
              if (name == '03-phone-hdr.mov') {
                expect(notice, contains('杜比视界'));
              }
              expect(detail['encoding_report']['metadata_warnings'], warnings);
              debugPrint('$name $notice');
            }
            final artifact = artifacts.single;
            expect((detail['outputs'] as List).single, artifact);
            final result = File(artifact['final_path']);
            expect(result.parent.path, output.resolveSymbolicLinksSync());
            expect(published.add(result.path), isTrue);
            expect(result.lengthSync(), artifact['size_bytes']);
            expect(result.lengthSync(), inInclusiveRange(1, 2000000));
            debugPrint(
              '$name $id ${current['id']} ${result.uri.pathSegments.last} ${result.lengthSync()}',
            );
          }
        }
        expect(published, hasLength(strict ? 6 - affected.length : 6));
        expect(
          output.listSync().whereType<File>().map(
            (f) => f.resolveSymbolicLinksSync(),
          ),
          unorderedEquals(published),
        );
        debugPrint(
          'Workers: ${instances.length}, progress attempts: ${progressed.length}, phases: $phases, outputs: ${published.length}',
        );
      } finally {
        try {
          await model.shutdown();
        } finally {
          model.dispose();
        }
      }
    },
    skip: inputs == null
        ? 'Set FRAMELEAN_TEST_MIXED and fresh runtime/data paths'
        : false,
    timeout: const Timeout(Duration(minutes: 12)),
  );
}
