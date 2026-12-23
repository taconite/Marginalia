import { Channel, invoke } from '@tauri-apps/api/core';
import type { Book } from '@/types/book';
import type { AppService } from '@/types/system';
import type { ClosableFile } from '@/utils/file';
import { resolveBookFile } from '@/services/bookService';

export interface PiConnection { mode: 'local' | 'ssh'; host: string }

export const PI_THINKING_LEVELS = ['off', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max'] as const;
export type PiThinkingLevel = (typeof PI_THINKING_LEVELS)[number];
export const DEFAULT_PI_MODEL = 'gpt-6.3-astra';
export const DEFAULT_PI_THINKING: PiThinkingLevel = 'high';

export interface PiModel {
  provider: string;
  id: string;
  thinking: boolean;
}

export interface EnsurePiSessionOptions {
  folder: string;
  reuseOnly?: boolean;
  provider?: string;
  model?: string;
  thinking?: PiThinkingLevel;
}

export function formatPiModelKey(model: Pick<PiModel, 'provider' | 'id'>): string {
  return `${model.provider}/${model.id}`;
}

export function resolveSelectedPiModel(models: PiModel[], selectedModel: string): PiModel | undefined {
  const trimmed = selectedModel.trim();
  if (!trimmed) return undefined;
  const lower = trimmed.toLowerCase();
  const exactKey = models.find((model) => formatPiModelKey(model) === trimmed)
    ?? models.find((model) => formatPiModelKey(model).toLowerCase() === lower);
  if (exactKey) return exactKey;
  // Values containing "/" are persisted provider/model pairs; never match another
  // provider whose model ID happens to contain the same string.
  if (trimmed.includes('/')) return undefined;
  return models.find((model) => model.id === trimmed)
    ?? models.find((model) => model.id.toLowerCase() === lower);
}

export function piFolderRequest(
  folder: string,
  model: PiModel | undefined,
  thinking: PiThinkingLevel,
): EnsurePiSessionOptions {
  if (!model) return { folder, reuseOnly: true };
  return {
    folder,
    provider: model.provider,
    model: model.id,
    ...(model.thinking && { thinking }),
  };
}

function hostRequest<T>(
  connection: PiConnection | undefined,
  request: object,
  operationId: string = crypto.randomUUID(),
  onEvent = new Channel<PiSubscriptionEvent>(),
): Promise<T> {
  const sshHost = connection?.mode === 'ssh' ? connection.host : null;
  return invoke<T>('pi_host', { sshHost, operationId, request, onEvent });
}

export async function preparePiDocument(path: string | undefined, connection: PiConnection, operationId: string): Promise<string | undefined> {
  if (!path || connection.mode === 'local') return path;
  const result = await hostRequest<{ path: string }>(connection, { op: 'receive', path }, operationId);
  return result.path;
}

export interface PiSession {
  socketPath: string;
  cwd: string;
  pid: number;
  createdAt: number;
}

export interface ReadingContext {
  pdfPath?: string;
  page: number | null;
  selectedText: string;
}

export type PiSubscriptionEvent =
  | { type: 'subscribed' }
  | { type: 'assistant'; content: string; timestamp: number };

const MAX_SELECTED_TEXT_CHARS = 12_000;

function clipText(text: string, maxChars: number): string {
  const normalized = text.trim();
  if (normalized.length <= maxChars) return normalized;
  return `${normalized.slice(0, maxChars)}\n[excerpt truncated by Marginalia]`;
}

export async function resolveLocalPdfPath(
  service: Pick<AppService, 'exists' | 'readDirectory' | 'resolveFilePath' | 'openFile'>,
  book: Book,
): Promise<string | undefined> {
  if (book.format !== 'PDF') return undefined;
  const location = await resolveBookFile({
    exists: service.exists.bind(service), readDir: service.readDirectory.bind(service),
  }, book);
  const path = location.base === 'Books'
    ? await service.resolveFilePath(location.path, location.base)
    : location.path;
  if (!path || !/^(\/|[a-z]:[\\/])/i.test(path)) {
    throw new Error('Unable to resolve a local PDF for this document');
  }
  const file = await service.openFile(path, 'None');
  try {
    await file.slice(0, 1).arrayBuffer();
  } finally {
    if ('close' in file) await (file as ClosableFile).close();
  }
  return path;
}

export function buildPiPrompt(question: string, context: ReadingContext): string {
  const parts: string[] = [];
  if (context.pdfPath) parts.push(`PDF path: ${JSON.stringify(context.pdfPath)}`);
  const selectedText = clipText(context.selectedText, MAX_SELECTED_TEXT_CHARS);
  if (selectedText) {
    const page = context.page !== null ? ` (page ${context.page})` : '';
    parts.push(`Selected passage${page}:\n${selectedText.split('\n').map((line) => `> ${line}`).join('\n')}`);
  }
  parts.push(question.trim() || !selectedText ? question : 'What does this passage mean?');
  return parts.join('\n\n');
}

export function listPiModels(connection: PiConnection, signal: AbortSignal): Promise<PiModel[]> {
  return new Promise((resolve, reject) => {
    signal.throwIfAborted();
    const operationId = crypto.randomUUID();
    const cancel = () => {
      cleanup();
      reject(signal.aborted ? signal.reason : new Error('Model discovery timed out. Click Refresh to retry.'));
      void unsubscribePiMessages(operationId).catch((error) => {
        console.error('Failed to cancel Pi model discovery', error);
      });
    };
    const timer = setTimeout(cancel, 10_000);
    const cleanup = () => {
      clearTimeout(timer);
      signal.removeEventListener('abort', cancel);
    };
    signal.addEventListener('abort', cancel);
    hostRequest<PiModel[]>(connection, { op: 'models' }, operationId).finally(cleanup).then(resolve, reject);
  });
}

export function ensurePiSession(
  options: EnsurePiSessionOptions,
  connection?: PiConnection,
  operationId: string = crypto.randomUUID(),
): Promise<PiSession> {
  const { folder, provider, model, thinking } = options;
  const request: EnsurePiSessionOptions = { folder };
  if (options.reuseOnly) request.reuseOnly = true;
  if (provider?.trim()) request.provider = provider.trim();
  if (model?.trim()) request.model = model.trim();
  if (thinking?.trim()) request.thinking = thinking;
  return hostRequest(connection, { op: 'ensure', ...request }, operationId);
}

export function listPiSessions(connection?: PiConnection): Promise<PiSession[]> {
  return hostRequest(connection, { op: 'discover' });
}

export function sendPiPrompt(socketPath: string, message: string, connection?: PiConnection): Promise<void> {
  if (connection?.mode === 'ssh') return hostRequest(connection, { op: 'relay', socketPath, request: { type: 'prompt', message } });
  return invoke<void>('send_pi_prompt', { socketPath, message });
}

export function subscribePiMessages(
  subscriptionId: string,
  socketPath: string,
  onEvent: (event: PiSubscriptionEvent) => void,
  connection?: PiConnection,
): Promise<void> {
  const channel = new Channel<PiSubscriptionEvent>();
  channel.onmessage = onEvent;
  if (connection?.mode === 'ssh') return hostRequest(connection, { op: 'relay', socketPath, request: { type: 'subscribe' } }, subscriptionId, channel);
  return invoke<void>('subscribe_pi_messages', { subscriptionId, socketPath, onEvent: channel });
}

export function unsubscribePiMessages(subscriptionId: string): Promise<void> {
  return invoke<void>('unsubscribe_pi_messages', { subscriptionId });
}
