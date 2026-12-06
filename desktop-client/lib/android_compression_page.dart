import 'package:flutter/material.dart';
import 'package:flutter/services.dart';

class AndroidCompressionPage extends StatefulWidget {
  const AndroidCompressionPage({super.key});
  @override
  State<AndroidCompressionPage> createState() => _AndroidCompressionPageState();
}

class _AndroidCompressionPageState extends State<AndroidCompressionPage>
    with WidgetsBindingObserver {
  static const channel = MethodChannel('framelean/android-video');
  List<Map> tasks = [];
  Map? source;
  String? error;
  bool busy = false;
  int revision = 0;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    channel.setMethodCallHandler((call) async {
      if (mounted && call.method == 'tasks') {
        revision++;
        setState(() => tasks = (call.arguments as List).cast<Map>());
      }
    });
    refresh();
  }

  Future<void> refresh() async {
    final version = ++revision;
    try {
      final values = await channel.invokeListMethod('snapshot');
      if (mounted && revision == version) {
        setState(() => tasks = (values ?? []).cast<Map>());
      }
    } on PlatformException catch (e) {
      if (mounted) setState(() => error = e.message);
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (state == AppLifecycleState.resumed) refresh();
  }

  @override
  void dispose() {
    WidgetsBinding.instance.removeObserver(this);
    channel.setMethodCallHandler(null);
    super.dispose();
  }

  Future<void> run(String action, [Map? task]) async {
    if (busy) return;
    setState(() {
      busy = true;
      error = null;
    });
    try {
      final args = <String, dynamic>{if (task != null) 'id': task['id']};
      if (action == 'pick') {
        final picked = await channel.invokeMapMethod('pick');
        if (mounted && picked != null) setState(() => source = picked);
      } else {
        if (action == 'compress') {
          args.addAll(Map<String, dynamic>.from(source!));
        }
        try {
          await channel.invokeMethod(action, args);
        } on PlatformException catch (e) {
          if (action != 'retry' || e.code != 'source_access') rethrow;
          final replacement = await channel.invokeMapMethod('pick');
          if (replacement == null) return;
          await channel.invokeMethod('retry', {...args, ...replacement});
        }
        if (mounted && action == 'compress') setState(() => source = null);
      }
      await refresh();
    } on PlatformException catch (e) {
      if (mounted) setState(() => error = e.message ?? '操作失败');
    } finally {
      if (mounted) setState(() => busy = false);
    }
  }

  Future<void> discard(Map t) async {
    final yes = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        title: const Text('放弃这项任务？'),
        content: Text(t['name']),
        actions: [
          TextButton(
            onPressed: () => Navigator.pop(context, false),
            child: const Text('保留'),
          ),
          FilledButton(
            onPressed: () => Navigator.pop(context, true),
            child: const Text('确认放弃'),
          ),
        ],
      ),
    );
    if (yes == true && mounted) await run('discard', t);
  }

  Widget row(Map t) {
    final state = t['state'];
    final progress = t['progress'] as int?;
    return Card(
      child: Padding(
        padding: const EdgeInsets.all(12),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Text(t['name'], style: Theme.of(context).textTheme.titleMedium),
            if (state == 'encoding') ...[
              LinearProgressIndicator(
                value: progress == null ? null : progress / 100,
              ),
              Text(progress == null ? '正在准备压缩' : '正在压缩 $progress%'),
            ],
            if (state == 'ready' || state == 'saved' || state == 'saving')
              Text('原文件 ${t['inputBytes']} 字节 → 压缩后 ${t['outputBytes']} 字节'),
            if (t['message'] != null) Text(t['message']),
            if (state == 'encoding' && t['message'] != null)
              TextButton(
                onPressed: busy ? null : () => run('appSettings'),
                child: const Text('打开应用设置'),
              ),
            if (state == 'saving') const Text('正在保存'),
            Wrap(
              children: [
                if (state == 'ready')
                  TextButton(
                    onPressed: busy ? null : () => run('save', t),
                    child: const Text('保存到下载目录'),
                  ),
                if (state == 'saved')
                  TextButton(
                    onPressed: busy ? null : () => run('open', t),
                    child: const Text('打开结果'),
                  ),
                if (state == 'interrupted' || state == 'failed')
                  TextButton(
                    onPressed:
                        busy || tasks.any((v) => v['state'] == 'encoding')
                        ? null
                        : () => run('retry', t),
                    child: const Text('从头重试'),
                  ),
                if (['ready', 'failed', 'interrupted'].contains(state))
                  TextButton(
                    onPressed: busy ? null : () => discard(t),
                    child: const Text('放弃'),
                  ),
              ],
            ),
          ],
        ),
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    final active = tasks.any((t) => t['state'] == 'encoding');
    final sections = {
      '正在处理': {'encoding'},
      '待保存': {'ready', 'saving'},
      '需要处理': {'interrupted', 'failed'},
      '已保存': {'saved'},
    };
    return Scaffold(
      appBar: AppBar(title: const Text('视频压缩')),
      body: ListView(
        padding: const EdgeInsets.all(20),
        children: [
          OutlinedButton(
            onPressed: busy || active ? null : () => run('pick'),
            child: const Text('选择 H.264 MP4'),
          ),
          if (source != null) ...[
            Text(source!['name']),
            FilledButton(
              onPressed: busy || active ? null : () => run('compress'),
              child: const Text('开始压缩'),
            ),
          ],
          if (error != null) Text(error!),
          for (final section in sections.entries)
            if (tasks.any((t) => section.value.contains(t['state']))) ...[
              const SizedBox(height: 16),
              Text(section.key, style: Theme.of(context).textTheme.titleLarge),
              for (final t in tasks.where(
                (t) => section.value.contains(t['state']),
              ))
                row(t),
            ],
        ],
      ),
    );
  }
}
