import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:framelean/engine_gateway.dart';
import 'package:framelean/processing_model.dart';

void main() {
  // Generate topics.mp4 and smpte2084.mp4 with p3_analysis.annotated_video
  // and hdr.fixture(root, hdr.PQ) from scripts/test.
  final fixtures = Platform.environment['FRAMELEAN_TEST_VIDEO_CONTROLS'];
  test(
    'review and execute advice, preserve HDR, convert SDR and report fallback',
    () async {
      final data = Directory(Platform.environment['FRAMELEAN_DATA_DIR']!);
      expect(data.existsSync(), isFalse);
      expect(
        Directory(Platform.environment['FRAMELEAN_RUNTIME_DIR']!).existsSync(),
        isFalse,
      );
      final output = await Directory('${data.parent.path}/out')
          .create(recursive: true);
      final clip = File('$fixtures/topics.mp4').resolveSymbolicLinksSync();
      final pq = File('$fixtures/smpte2084.mp4').resolveSymbolicLinksSync();
      final model = ProcessingModel(EngineGateway())..setOutput(output.path);
      Future<void> until(bool Function() ready) async {
        for (var n = 0; n < 100; n++) {
          expect(model.error, isNull);
          if (ready()) return;
          await Future<void>.delayed(const Duration(milliseconds: 150));
          await model.refresh();
        }
        fail('Worker timeout');
      }

      Future<Map> review(String path, String profile) async {
        final before = model.rows('tasks').length;
        await model.analyze([path], profile: profile);
        await until(
          () => model.rows('analyses').first['status'] == 'succeeded',
        );
        final row = model.rows('analyses').first;
        expect(row['input'], path);
        expect(row['analysis_profile'], profile);
        expect(model.rows('tasks'), hasLength(before));
        return row;
      }

      Map attempt(String id) =>
          model.rows('attempts').singleWhere((e) => e['task_id'] == id);
      Future<void> done(List<String> ids) async {
        await until(
          () => ids.every((id) => attempt(id)['status'] == 'succeeded'),
        );
        for (final id in ids) {
          final e = attempt(id);
          final out = model
              .rows('outputs')
              .singleWhere((o) => o['attempt_id'] == e['id']);
          expect(File(out['final_path']).lengthSync(), out['size_bytes']);
        }
      }

      try {
        await model.refresh();
        await model.command('queue/pause', {});
        await model.analyze([clip], profile: 'advice');
        final queued = model.rows('analyses').first['id'];
        await model.command('cancel', {'analysis_id': queued});
        expect(model.rows('analyses').first['status'], 'canceled');
        await model.command('queue/resume', {});
        final rejected = await review(pq, 'advice');
        await model.applyAdvice(rejected['id']);
        expect(model.error, contains('HDR'));
        expect(model.rows('tasks'), isEmpty);
        expect(output.listSync(), isEmpty);
        var count = 0;
        for (final profile in ['advice', 'advice_ai']) {
          final source = await review(clip, profile);
          final advice = source['media_json']['advice'];
          final ranges = advice['ranges'] as List;
          expect(ranges, isNotEmpty);
          if (profile == 'advice_ai') {
            expect(advice['model']['inferences'], greaterThan(0));
          }
          await model.command('queue/pause', {});
          await model.applyAdvice(source['id']);
          expect(model.error, isNull);
          final ids = model.submittedTaskIds;
          expect(ids.toSet(), hasLength(ranges.length));
          count += ids.length;
          expect(model.rows('tasks'), hasLength(count));
          for (final (index, id) in ids.indexed) {
            final task = model.rows('tasks').singleWhere((t) => t['id'] == id);
            expect(task['analysis_id'], source['id']);
            expect(task['intent_json']['preservation'], 'preserve');
            expect(task['plan_json']['segment']['requested'], ranges[index]);
          }
          await model.applyAdvice(source['id']);
          expect(model.error, isNotNull);
          expect(model.rows('tasks'), hasLength(count));
          final old = attempt(ids.first)['id'];
          await model.command('cancel', {'attempt_id': old});
          await model.command('retry', {'task_id': ids.first});
          expect(attempt(ids.first)['id'], isNot(old));
          await model.command('queue/resume', {});
          await done(ids);
          printOnFailure(
            '$profile ${ids.length} segments, preset ${advice['preset']}',
          );
        }
        await model.selectVideo(
          hdr: HdrMode.preserve,
          encoder: VideoEncoder.videotoolbox,
        );
        expect(model.canProcess(rejected['id']), isFalse);
        for (final (path, hdr, encoder, expected) in [
          (pq, HdrMode.preserve, VideoEncoder.auto, '已保留 HDR 基础层'),
          (pq, HdrMode.sdr, VideoEncoder.software, '已转换为 SDR'),
          (
            clip,
            HdrMode.defaults,
            VideoEncoder.videotoolbox,
            'h264_videotoolbox',
          ),
        ]) {
          await model.selectVideo(hdr: hdr, encoder: encoder);
          await model.compressPaths([path]);
          expect(model.error, isNull);
          final ids = model.submittedTaskIds;
          await done(ids);
          final detail = await model.gateway.call('task', {
            'task_id': ids.single,
          });
          final report = detail['encoding_report'];
          final notice = ProcessingModel.encodingNotice(attempt(ids.single));
          expect(notice, contains(expected));
          expect(report['requested_encoder'], encoder.name);
          if (encoder == VideoEncoder.auto) {
            expect(notice, contains('unsupported_output_format'));
            expect(
              ProcessingModel.metadataNotice(detail),
              contains('Mastering display metadata'),
            );
          }
          if (encoder == VideoEncoder.videotoolbox) {
            expect(report['hardware_accelerated'], isTrue);
          }
          count++;
        }
        expect(output.listSync(), hasLength(count));
        expect(model.rows('outputs'), hasLength(count));
      } finally {
        await model.shutdown();
        model.dispose();
      }
    },
    skip: fixtures == null
        ? 'Set FRAMELEAN_TEST_VIDEO_CONTROLS and fresh data/runtime paths'
        : false,
    timeout: const Timeout(Duration(minutes: 3)),
  );
}
