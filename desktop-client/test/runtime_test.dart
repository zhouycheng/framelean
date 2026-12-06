import 'dart:io';
import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:framelean/engine_gateway.dart';
import 'package:framelean/processing_model.dart';
import 'package:framelean/export_dialog.dart';

Future<void> until(bool Function() predicate) async {
  for (var n = 0; n < 600; n++) {
    if (predicate()) return;
    await Future<void>.delayed(const Duration(milliseconds: 100));
  }
  fail('Worker timeout');
}

void main() {
  final sample = Platform.environment['FRAMELEAN_TEST_SAMPLE'];
  test(
    'v6 real execution and model reconnect',
    () async {
      final parent = Directory(Platform.environment['FRAMELEAN_DATA_DIR']!)
          .parent;
      await parent.create(recursive: true);
      final output = await parent.createTemp('framelean-v6-ui-');
      var model = ProcessingModel(EngineGateway())..start();
      try {
        await until(
          () => model.connected && model.snapshot['lifecycle'] == 'ready',
        );
        await model.analyze([sample!]);
        await model.command('queue/resume', {});
        await until(
          () => model.rows('analyses').any((a) => a['status'] == 'succeeded'),
        );
        final id = model.rows('analyses').last['id'] as String;
        await until(() => model.canProcess(id));
        model.setOutput(output.path);
        await model.enqueue([id], preset: 'quality');
        model.dispose();
        model = ProcessingModel(EngineGateway())..start();
        await until(
          () => model.rows('outputs').any((o) => o['status'] == 'succeeded'),
        );
        expect(
          await File(model.rows('outputs').last['final_path'] as String)
              .exists(),
          true,
        );
        expect(
          model.rows('tasks').last['plan_json']['parameters']['video']['crf'],
          18,
        );
        final cli = model.gateway.executable;
        await model.analyze([sample], profile: 'size_budget');
        await until(
          () => model
              .rows('analyses')
              .any(
                (a) =>
                    a['analysis_profile'] == 'size_budget' &&
                    a['status'] == 'succeeded',
              ),
        );
        final budgetId =
            model
                    .rows('analyses')
                    .firstWhere(
                      (a) =>
                          a['analysis_profile'] == 'size_budget' &&
                          a['status'] == 'succeeded',
                    )['id']
                as String;
        model.setOutput(output.path);
        final previousCount = model.rows('tasks').length;
        await model.enqueue([budgetId], targetMb: '0.000001');
        expect(model.error, contains('目标大小过小'));
        await model.refresh();
        expect(model.rows('tasks').length, previousCount);
        await model.enqueue([budgetId], targetMb: '1', maxHeight: 480);
        expect(model.error, isNull);
        await until(
          () => model
              .rows('tasks')
              .any(
                (t) =>
                    t['intent_json']?['target_bytes'] == 1000000 &&
                    t['plan_json'] != null,
              ),
        );
        final target = model
            .rows('tasks')
            .firstWhere((t) => t['intent_json']?['target_bytes'] == 1000000);
        expect(
          target['plan_json']['parameters']['video']['rate_control'],
          'two_pass',
        );
        final wave = '${output.path}/audio.wav';
        final generated = await Process.run('ffmpeg', [
          '-v',
          'error',
          '-f',
          'lavfi',
          '-i',
          'sine=duration=1:sample_rate=48000',
          '-ac',
          '2',
          '-c:a',
          'pcm_s16le',
          wave,
        ]);
        expect(generated.exitCode, 0, reason: generated.stderr.toString());
        final canonicalWave = await File(wave).resolveSymbolicLinks();
        await model.analyze([canonicalWave]);
        await until(
          () => model
              .rows('analyses')
              .any(
                (a) =>
                    a['input'] == canonicalWave && a['status'] == 'succeeded',
              ),
        );
        final aid =
            model
                    .rows('analyses')
                    .firstWhere((a) => a['input'] == canonicalWave)['id']
                as String;
        await until(() => model.canProcess(aid));
        await model.enqueue([aid]);
        await until(
          () => model
              .rows('tasks')
              .any((t) => t['plan_json']?['parameters']?['mode'] == 'audio'),
        );
        final picture = '${output.path}/image.png';
        await File(picture).writeAsBytes(
          base64Decode(
            'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGMQCZgAAAFwAPXPFaVCAAAAAElFTkSuQmCC',
          ),
        );
        final image = await Process.run(cli, [
          '--json',
          'compress',
          picture,
          '--output',
          output.path,
          '--wait',
        ]);
        expect(image.exitCode, 0, reason: "${image.stdout}\n${image.stderr}");
        final split = await Process.run(cli, [
          '--json',
          'split',
          sample,
          '--range',
          '0.25:1.5',
          '--output',
          output.path,
          '--wait',
        ]);
        expect(split.exitCode, 0, reason: "${split.stdout}\n${split.stderr}");
        await until(
          () =>
              model
                  .rows('tasks')
                  .any(
                    (t) => t['plan_json']?['parameters']?['mode'] == 'image',
                  ) &&
              model
                  .rows('tasks')
                  .any((t) => t['plan_json']?['segment']?['index'] == 1),
        );
        Future<List<String>> export(
          String analysisId,
          Map<String, dynamic> intent,
          String format,
          int count,
        ) async {
          final choices = await model.exportChoices([analysisId], intent);
          final choice = choices.firstWhere((c) => c['container'] == format);
          final preview = await model.preview(
            [analysisId],
            choice,
            intent: intent,
          );
          expect(preview.single['result']['plans'], hasLength(count));
          final accepted = await model.submitPlans(preview, output.path);
          final ids = (accepted['attempt_ids'] as List).cast<String>();
          expect(ids, hasLength(count));
          await until(
            () => ids.every(
              (id) => model
                  .rows('outputs')
                  .any(
                    (o) => o['attempt_id'] == id && o['status'] == 'succeeded',
                  ),
            ),
          );
          return [
            for (final id in ids)
              model
                      .rows('outputs')
                      .firstWhere((o) => o['attempt_id'] == id)['final_path']
                  as String,
          ];
        }

        final convertedAudio = await export(
          aid,
          {'operation': 'convert', 'preservation': 'preserve'},
          'flac',
          1,
        );
        Future<String> pcmHash(String path) async {
          final r = await Process.run('ffmpeg', [
            '-v',
            'error',
            '-i',
            path,
            '-map',
            '0:a:0',
            '-c:a',
            'pcm_s32le',
            '-f',
            'hash',
            '-',
          ]);
          expect(r.exitCode, 0, reason: r.stderr.toString());
          return r.stdout.toString();
        }

        expect(await pcmHash(convertedAudio.single), await pcmHash(wave));
        final metadata = File('${output.path}/chapters.txt');
        await metadata.writeAsString(
          ';FFMETADATA1\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=0\nEND=2000\ntitle=Intro\n[CHAPTER]\nTIMEBASE=1/1000\nSTART=2000\nEND=4000\ntitle=End\n',
        );
        final movie = File('${output.path}/chapters.mp4');
        final makeMovie = await Process.run('ffmpeg', [
          '-v',
          'error',
          '-i',
          sample,
          '-i',
          metadata.path,
          '-t',
          '4',
          '-map',
          '0:v',
          '-map',
          '0:a',
          '-map_metadata',
          '1',
          '-c:v',
          'libx264',
          '-x264-params',
          'keyint=24:min-keyint=24:scenecut=0:open-gop=0',
          '-c:a',
          'aac',
          movie.path,
        ]);
        expect(makeMovie.exitCode, 0, reason: makeMovie.stderr.toString());
        final moviePath = await movie.resolveSymbolicLinks();
        await model.analyze([moviePath], profile: 'split');
        await until(
          () => model
              .rows('analyses')
              .any(
                (a) => a['input'] == moviePath && a['status'] == 'succeeded',
              ),
        );
        final splitId =
            model
                    .rows('analyses')
                    .firstWhere((a) => a['input'] == moviePath)['id']
                as String;
        for (final (rule, mode, input, count) in [
          ('duration', 'accurate', '3', 2),
          ('ranges', 'fast', '0.1:1.7\n2.1:3.8', 2),
          ('chapters', 'accurate', '', 2),
        ]) {
          final outputs = await export(
            splitId,
            {
              'operation': 'split',
              'preservation': 'preserve',
              'split': splitRule(rule, mode, input),
            },
            'mp4',
            count,
          );
          for (final path in outputs) {
            final decode = await Process.run('ffmpeg', [
              '-v',
              'error',
              '-xerror',
              '-i',
              path,
              '-f',
              'null',
              '-',
            ]);
            expect(decode.exitCode, 0, reason: decode.stderr.toString());
          }
        }
        await model.command('queue/pause', {});
        await model.enqueue([aid]);
        await model.enqueue([aid]);
        await until(
          () =>
              model
                  .rows('attempts')
                  .where((a) => a['status'] == 'queued')
                  .length ==
              2,
        );
        final next = model.snapshot['queue']['next_attempt_id'];
        final waiting = model
            .rows('attempts')
            .singleWhere((a) => a['status'] == 'queued' && a['id'] != next);
        await model.command('queue/top', {'task_id': waiting['task_id']});
        await until(
          () => model.snapshot['queue']['next_attempt_id'] == waiting['id'],
        );
        await model.shutdown();
      } finally {
        model.dispose();
        await output.delete(recursive: true);
      }
    },
    skip: sample == null
        ? 'Set FRAMELEAN_TEST_SAMPLE and isolated runtime/data directories'
        : false,
    timeout: const Timeout(Duration(minutes: 6)),
  );
}
