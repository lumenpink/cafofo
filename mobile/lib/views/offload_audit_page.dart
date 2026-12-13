import 'package:flutter/material.dart';
import '../config/app_config.dart';
import '../models/media_item.dart';
import '../services/offload_audit.dart';

/// Tela de auditoria do offload (ADR-007, #68): arquivos antigos
/// ainda no dispositivo, com a razão de cada um continuar e ações.
class OffloadAuditPage extends StatelessWidget {
  final List<MediaItem> items;
  final AppConfig config;
  final List<String> pinnedFolders;
  final void Function(AuditItem item, AuditAction action)? onAction;

  const OffloadAuditPage({
    super.key,
    required this.items,
    this.config = const AppConfig(),
    this.pinnedFolders = const [],
    this.onAction,
  });

  @override
  Widget build(BuildContext context) {
    final audit = auditOldFiles(
      items,
      thresholdDays: config.retentionDays,
      pinnedFolders: pinnedFolders,
    );
    return Scaffold(
      appBar: AppBar(title: const Text('Auditoria do dispositivo')),
      body: audit.isEmpty
          ? Center(
              child: Padding(
                padding: const EdgeInsets.all(24),
                child: Text(
                  'Nenhum arquivo com mais de ${config.retentionDays} dias '
                  'neste aparelho. Está tudo em dia.',
                  textAlign: TextAlign.center,
                ),
              ),
            )
          : ListView.builder(
              itemCount: audit.length,
              itemBuilder: (context, index) {
                final entry = audit[index];
                return Card(
                  margin:
                      const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
                  child: Padding(
                    padding: const EdgeInsets.all(12),
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Text(
                          entry.item.fileName,
                          style: const TextStyle(fontWeight: FontWeight.bold),
                        ),
                        const SizedBox(height: 4),
                        Text('${entry.ageDays} dias neste aparelho'),
                        Text(
                          entry.reasonLabel,
                          style: TextStyle(
                            color: Theme.of(context).colorScheme.primary,
                          ),
                        ),
                        const SizedBox(height: 8),
                        Wrap(
                          spacing: 8,
                          children: [
                            for (final action in entry.actions)
                              OutlinedButton(
                                onPressed: onAction == null
                                    ? null
                                    : () => onAction!(entry, action),
                                child: Text(action.label),
                              ),
                          ],
                        ),
                      ],
                    ),
                  ),
                );
              },
            ),
    );
  }
}
