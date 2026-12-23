import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { Book } from '@/types/book';
import {
  PI_LAST_FOLDER_KEY,
  PI_START_MODEL_KEY,
  PI_START_THINKING_KEY,
  bookFolderStorageKey,
  useChatStore,
} from '@/store/chatStore';

const invokeMock = vi.hoisted(() => vi.fn());
const channels = vi.hoisted(() => [] as Array<{ onmessage?: (message: unknown) => void }>);

vi.mock('@tauri-apps/api/core', () => ({
  invoke: invokeMock,
  Channel: class {
    onmessage?: (message: unknown) => void;

    constructor() {
      channels.push(this);
    }
  },
}));

import {
  buildPiPrompt,
  ensurePiSession,
  formatPiModelKey,
  listPiModels,
  listPiSessions,
  piFolderRequest,
  preparePiDocument,
  resolveLocalPdfPath,
  resolveSelectedPiModel,
  sendPiPrompt,
  subscribePiMessages,
  unsubscribePiMessages,
} from './bridge';

describe('Pi bridge', () => {
  const local = { mode: 'local' as const, host: '' };
  const remote = { mode: 'ssh' as const, host: 'ubuntu-work' };
  const openai = { provider: 'openai', id: 'gpt-6.3-astra', thinking: true };
  const gateway = { provider: 'vercel-ai-gateway', id: 'openai/gpt-6.3-astra', thinking: true };
  const models = [gateway, openai];
  const defaults = { startModel: 'gpt-6.3-astra', startThinking: 'high' };

  afterEach(() => {
    vi.useRealTimers();
    useChatStore.setState(useChatStore.getInitialState(), true);
    localStorage.clear();
  });

  it.each([0, 1, 2, 3])('restores retained preferences from storage version %i', async (version) => {
    const preferences = { isOpen: true, isPinned: true, panelWidth: 520 };
    const connection = { selectedSocketPath: '/remote/pi.sock', connection: remote };
    const startup = {
      startModel: 'vercel-ai-gateway/openai/gpt-6.3-astra',
      startThinking: 'medium',
    };
    const state = version === 1
      ? { ...preferences, provider: 'anthropic', modelId: 'old-model', webSearchEnabled: true }
      : { ...preferences, ...connection, ...(version === 3 ? startup : {}) };
    localStorage.setItem('marginalia-chat', JSON.stringify({ version, state }));
    await useChatStore.persist.rehydrate();

    const expectedPersisted = {
      ...preferences,
      ...(version === 1 ? { selectedSocketPath: '', connection: local } : connection),
    };
    const expectedStartup = version === 3 ? startup : defaults;
    expect(useChatStore.getState()).toMatchObject({ ...expectedPersisted, ...expectedStartup });
    expect(useChatStore.getState()).not.toHaveProperty('provider');
    expect(useChatStore.getState()).not.toHaveProperty('modelId');
    expect(useChatStore.getState()).not.toHaveProperty('webSearchEnabled');
    if (version < 3) {
      expect(JSON.parse(localStorage.getItem('marginalia-chat')!)).toEqual({ version: 3, state: expectedPersisted });
    } else {
      expect(localStorage.getItem(PI_START_MODEL_KEY)).toBe(startup.startModel);
      expect(localStorage.getItem(PI_START_THINKING_KEY)).toBe(startup.startThinking);
    }
  });

  it('uses defaults for missing startup settings and migrates legacy inline preferences in v3', async () => {
    localStorage.setItem('marginalia-chat', JSON.stringify({
      version: 3,
      state: { isPinned: true, folderPath: '/legacy-last', bookFolders: { paper: '/legacy-paper' } },
    }));
    await useChatStore.persist.rehydrate();
    expect(useChatStore.getState()).toMatchObject({ isPinned: true, ...defaults, folderPath: '/legacy-last' });
    expect(useChatStore.getState().getBookFolder('paper')).toBe('/legacy-paper');
    expect(localStorage.getItem(bookFolderStorageKey('paper'))).toBe('/legacy-paper');
    expect(localStorage.getItem(PI_LAST_FOLDER_KEY)).toBe('/legacy-last');
  });

  it.each([
    [2, ''],
    [2, '   '],
    [3, ''],
    [3, '   '],
  ])('resets invalid v%i model %j and thinking on rehydrate', async (version, startModel) => {
    const state = { startModel, startThinking: 'unknown' };
    localStorage.setItem('marginalia-chat', JSON.stringify({ version, state }));
    await useChatStore.persist.rehydrate();
    expect(useChatStore.getState()).toMatchObject(defaults);
    expect(localStorage.getItem(PI_START_MODEL_KEY)).toBeNull();
    expect(localStorage.getItem(PI_START_THINKING_KEY)).toBeNull();
  });

  it('preserves folders and startup preferences across concurrent reader windows and page turns', async () => {
    // Window A opens paper A and changes folder, model, and thinking.
    useChatStore.getState().setConnection(remote);
    useChatStore.getState().setSelectedSocketPath('/tmp/live.sock');
    useChatStore.getState().setBookFolder('a', '/papers/a');
    useChatStore.getState().setStartModel('openai/gpt-6.3-astra');
    useChatStore.getState().setStartThinking('xhigh');
    expect(localStorage.getItem(bookFolderStorageKey('a'))).toBe('/papers/a');
    expect(localStorage.getItem(PI_START_MODEL_KEY)).toBe('openai/gpt-6.3-astra');
    expect(localStorage.getItem(PI_START_THINKING_KEY)).toBe('xhigh');

    // Window B had a stale default in-memory snapshot from before Window A wrote.
    const savedAfterA = localStorage.getItem('marginalia-chat')!;
    useChatStore.setState(useChatStore.getInitialState(), true);
    localStorage.setItem('marginalia-chat', savedAfterA);
    // Window B turns a page and saves paper B's folder.
    useChatStore.getState().updateBookContext('Paper B', 'Author', 'Chapter 1', 2);
    useChatStore.getState().setBookFolder('b', '/papers/b');

    // Window A's folder, model, and thinking must remain intact alongside Window B's folder.
    expect(localStorage.getItem(bookFolderStorageKey('a'))).toBe('/papers/a');
    expect(localStorage.getItem(bookFolderStorageKey('b'))).toBe('/papers/b');
    expect(localStorage.getItem(PI_LAST_FOLDER_KEY)).toBe('/papers/b');
    expect(localStorage.getItem(PI_START_MODEL_KEY)).toBe('openai/gpt-6.3-astra');
    expect(localStorage.getItem(PI_START_THINKING_KEY)).toBe('xhigh');
    const persisted = JSON.parse(localStorage.getItem('marginalia-chat')!).state;
    expect(persisted).not.toHaveProperty('bookFolders');
    expect(persisted).not.toHaveProperty('folderPath');
    expect(persisted).not.toHaveProperty('startModel');
    expect(persisted).not.toHaveProperty('startThinking');

    // Window B syncs startup preferences when notified of storage updates.
    useChatStore.getState().syncStartupPreferences();
    expect(useChatStore.getState()).toMatchObject({
      connection: local,
      selectedSocketPath: '',
      startModel: 'openai/gpt-6.3-astra',
      startThinking: 'xhigh',
    });
    expect(localStorage.getItem('marginalia-chat')).toBe(savedAfterA);

    // A fresh window sees both per-book folders, last-used fallback, and startup preferences.
    const saved = localStorage.getItem('marginalia-chat')!;
    useChatStore.setState(useChatStore.getInitialState(), true);
    localStorage.setItem('marginalia-chat', saved);
    await useChatStore.persist.rehydrate();
    expect(useChatStore.getState()).toMatchObject({ connection: remote, selectedSocketPath: '/tmp/live.sock' });
    expect(useChatStore.getState().getBookFolder('a')).toBe('/papers/a');
    expect(useChatStore.getState().getBookFolder('b')).toBe('/papers/b');
    expect(useChatStore.getState().getBookFolder('unseen')).toBe('/papers/b');
    expect(useChatStore.getState()).toMatchObject({
      startModel: 'openai/gpt-6.3-astra',
      startThinking: 'xhigh',
    });
  });

  it('prefers provider keys over matching gateway IDs and preserves slashes in model IDs', () => {
    expect(formatPiModelKey(openai)).toBe('openai/gpt-6.3-astra');
    expect(formatPiModelKey(gateway)).toBe('vercel-ai-gateway/openai/gpt-6.3-astra');
    expect(resolveSelectedPiModel(models, 'gpt-6.3-astra')).toEqual(openai);
    expect(resolveSelectedPiModel(models, 'openai/gpt-6.3-astra')).toEqual(openai);
    expect(resolveSelectedPiModel(models, 'vercel-ai-gateway/openai/gpt-6.3-astra')).toEqual(gateway);
  });

  it('does not silently switch providers when a provider-qualified model is unavailable', () => {
    expect(resolveSelectedPiModel([gateway], 'openai/gpt-6.3-astra')).toBeUndefined();
    expect(resolveSelectedPiModel([gateway], 'OPENAI/GPT-6.3-ASTRA')).toBeUndefined();
    expect(resolveSelectedPiModel([gateway], 'gpt-6.3-astra')).toBeUndefined();
  });

  it('falls back to case-insensitive model keys and IDs but not unrelated models', () => {
    expect(resolveSelectedPiModel(models, 'OPENAI/GPT-6.3-ASTRA')).toEqual(openai);
    expect(resolveSelectedPiModel(models, 'GPT-6.3-ASTRA')).toEqual(openai);
    expect(resolveSelectedPiModel(models, 'unknown')).toBeUndefined();
  });

  const request = { folder: '~/My Papers', provider: 'openai', model: 'gpt-6.3-astra', thinking: 'high' } as const;
  const session = { socketPath: '/tmp/pi.sock', cwd: '/home/user/My Papers', pid: 42, createdAt: 1 };

  it('only requests reuse when discovery fails or the saved provider is unavailable', async () => {
    const reuse = { folder: '/papers', reuseOnly: true };
    for (const available of [[], [gateway]]) {
      const selected = resolveSelectedPiModel(available, formatPiModelKey(openai));
      const options = piFolderRequest('/papers', selected, 'high');
      expect(options).toEqual(reuse);
      for (const connection of [local, remote]) {
        await ensurePiSession(options, connection, 'reuse');
        expect(invokeMock).toHaveBeenLastCalledWith('pi_host', expect.objectContaining({
          operationId: 'reuse', request: { op: 'ensure', ...reuse },
        }));
      }
    }
    expect(piFolderRequest(request.folder, openai, 'high')).toEqual(request);
    expect(piFolderRequest('/papers', { ...gateway, thinking: false }, 'high')).toEqual({
      folder: '/papers', provider: gateway.provider, model: gateway.id,
    });
  });

  it.each([local, remote])('discovers models and opens a folder over $mode', async (connection) => {
    const sshHost = connection.mode === 'ssh' ? connection.host : null;
    const controller = new AbortController();
    invokeMock.mockResolvedValueOnce(models).mockResolvedValueOnce(session);
    await expect(listPiModels(connection, controller.signal)).resolves.toEqual(models);
    controller.abort();
    expect(invokeMock).toHaveBeenCalledOnce();
    await expect(ensurePiSession(request, connection, 'open')).resolves.toEqual(session);
    expect(invokeMock).toHaveBeenNthCalledWith(1, 'pi_host', {
      sshHost, request: { op: 'models' }, operationId: expect.any(String), onEvent: channels[0],
    });
    expect(invokeMock).toHaveBeenNthCalledWith(2, 'pi_host', {
      sshHost, request: { op: 'ensure', ...request }, operationId: 'open', onEvent: channels[1],
    });
  });

  it.each(['timeout', 'close'])('cancels only the pending model command on %s', async (reason) => {
    vi.useFakeTimers();
    invokeMock.mockReturnValueOnce(new Promise(() => {})).mockResolvedValueOnce(undefined);
    const controller = new AbortController();
    const pending = listPiModels(remote, controller.signal);
    const { operationId } = invokeMock.mock.calls[0]![1];
    vi.advanceTimersByTime(9_999);
    expect(invokeMock).toHaveBeenCalledOnce();
    if (reason === 'close') controller.abort();
    else vi.advanceTimersByTime(1);
    if (reason === 'close') await expect(pending).rejects.toMatchObject({ name: 'AbortError' });
    else await expect(pending).rejects.toThrow('Model discovery timed out. Click Refresh to retry.');
    expect(invokeMock).toHaveBeenLastCalledWith('unsubscribe_pi_messages', { subscriptionId: operationId });
    controller.abort();
    vi.runAllTimers();
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });

  it('omits empty and whitespace-only optional fields from the local request', async () => {
    await ensurePiSession({ folder: '/papers', provider: '  ', model: '' }, local, 'folder-only');
    expect(invokeMock).toHaveBeenCalledWith('pi_host', expect.objectContaining({
      sshHost: null, operationId: 'folder-only', request: { op: 'ensure', folder: '/papers' },
    }));
  });

  it('routes SSH discovery, prompts and subscriptions to the selected host', async () => {
    invokeMock.mockResolvedValue([]);
    await listPiSessions(remote);
    await sendPiPrompt('/remote/pi.sock', 'Question', remote);
    const onEvent = vi.fn();
    await subscribePiMessages('ssh-sub', '/remote/pi.sock', onEvent, remote);
    expect(invokeMock.mock.calls.map(([command, args]) => [command, args.sshHost, args.request])).toEqual([
      ['pi_host', remote.host, { op: 'discover' }],
      ['pi_host', remote.host, { op: 'relay', socketPath: '/remote/pi.sock', request: { type: 'prompt', message: 'Question' } }],
      ['pi_host', remote.host, { op: 'relay', socketPath: '/remote/pi.sock', request: { type: 'subscribe' } }],
    ]);
    expect(invokeMock.mock.calls[2]?.[1].operationId).toBe('ssh-sub');
    channels[2]?.onmessage?.({ type: 'assistant', content: 'Reply', timestamp: 1 });
    expect(onEvent).toHaveBeenCalledWith({ type: 'assistant', content: 'Reply', timestamp: 1 });
  });
  it('prepares a remote PDF and propagates transfer failures without sending', async () => {
    invokeMock.mockResolvedValueOnce({ path: '/remote/cache/digest.pdf' });
    await expect(preparePiDocument('/Mac/Paper With Spaces.pdf', remote, 'upload')).resolves.toBe('/remote/cache/digest.pdf');
    expect(invokeMock).toHaveBeenCalledWith('pi_host', expect.objectContaining({ operationId: 'upload', request: { op: 'receive', path: '/Mac/Paper With Spaces.pdf' } }));
    invokeMock.mockRejectedValueOnce(new Error('upload interrupted'));
    await expect(preparePiDocument('/Mac/paper.pdf', remote, 'failed')).rejects.toThrow('upload interrupted');
    expect(invokeMock).toHaveBeenCalledTimes(2);
    await expect(preparePiDocument('/local/paper.pdf', { mode: 'local', host: '' }, 'local')).resolves.toBe('/local/paper.pdf');
    await expect(preparePiDocument(undefined, remote, 'no-pdf')).resolves.toBeUndefined();
    expect(invokeMock).toHaveBeenCalledTimes(2);
  });
  it('clears the session when its connection changes', () => {
    useChatStore.getState().setSelectedSocketPath('/local/pi.sock');
    useChatStore.getState().setConnection(remote);
    expect(useChatStore.getState().selectedSocketPath).toBe('');
    useChatStore.getState().setConnection({ mode: 'local', host: '' });
  });
  it.each([
    ['another book opened', 'a', ['b'], 'b', false],
    ['panel restored', null, ['b'], 'b', false],
    ['target still open', 'a', ['a', 'b'], 'a', true],
    ['ambiguous remaining books', 'a', ['b', 'c'], null, false],
    ['all books closed', 'a', [], null, false],
    ['same book in a new view', 'a-old', ['a-new'], 'a-new', false],
  ] as const)('reconciles document context: %s', (_name, previous, keys, expected, keepSelection) => {
    const selection = { bookKey: previous ?? '', selectedText: 'Old passage', chapterTitle: '', bookTitle: '', bookAuthor: '', page: 1 };
    useChatStore.setState({ isOpen: true, bookKey: previous, pendingContext: previous ? selection : null });
    useChatStore.getState().reconcileBooks([...keys]);
    expect(useChatStore.getState().bookKey).toBe(expected);
    expect(useChatStore.getState().pendingContext).toBe(keepSelection ? selection : null);
  });

  const book = { format: 'PDF', hash: 'book-id', title: 'A Paper With Spaces' } as Book;
  const pdfPath = '/library/book-id/A Paper With Spaces.pdf';
  const read = vi.fn().mockResolvedValue(new ArrayBuffer(1));
  const close = vi.fn().mockResolvedValue(undefined);
  const file = { slice: () => ({ arrayBuffer: read }), close } as unknown as File;
  const service = {
    exists: vi.fn().mockResolvedValue(true),
    readDirectory: vi.fn().mockResolvedValue([]),
    resolveFilePath: vi.fn().mockResolvedValue(pdfPath),
    openFile: vi.fn().mockResolvedValue(file),
  };

  it.each(['selected passage', ''])('includes the readable PDF path with selection %j', async (selectedText) => {
    const path = await resolveLocalPdfPath(service, book);
    const prompt = buildPiPrompt('Question', {
      pdfPath: path,
      page: 1, selectedText,
    });
    expect(prompt).toContain(`PDF path: ${JSON.stringify(pdfPath)}`);
    expect(service.exists).toHaveBeenCalledWith('book-id/A Paper With Spaces.pdf', 'Books');
    expect(service.openFile).toHaveBeenCalledWith(pdfPath, 'None');
    expect(read).toHaveBeenCalled();
    expect(close).toHaveBeenCalled();
  });

  it('uses a transient file only when the library copy is absent', async () => {
    service.exists.mockResolvedValueOnce(false);
    await expect(resolveLocalPdfPath(service, { ...book, filePath: '/tmp/Paper.pdf' })).resolves.toBe('/tmp/Paper.pdf');
    expect(service.openFile).toHaveBeenLastCalledWith('/tmp/Paper.pdf', 'None');
  });
  it('uses the reader filename fallback when a library PDF title has changed', async () => {
    service.exists.mockResolvedValueOnce(false);
    service.readDirectory.mockResolvedValueOnce([{ path: 'cover.png' }, { path: 'Original Title.pdf' }]);
    service.resolveFilePath.mockResolvedValueOnce('/library/book-id/Original Title.pdf');
    await expect(resolveLocalPdfPath(service, book)).resolves.toBe('/library/book-id/Original Title.pdf');
    expect(service.readDirectory).toHaveBeenCalledWith('book-id', 'Books');
    expect(service.resolveFilePath).toHaveBeenLastCalledWith('book-id/Original Title.pdf', 'Books');
    expect(service.openFile).toHaveBeenLastCalledWith('/library/book-id/Original Title.pdf', 'None');
  });

  it('rejects missing files and unreadable PDFs, closing an opened file', async () => {
    service.exists.mockResolvedValueOnce(false);
    await expect(resolveLocalPdfPath(service, book)).rejects.toThrow('Book file not found');
    service.resolveFilePath.mockRejectedValueOnce(new Error('resolution failed'));
    await expect(resolveLocalPdfPath(service, book)).rejects.toThrow('resolution failed');
    read.mockRejectedValueOnce(new Error('permission denied'));
    close.mockClear();
    await expect(resolveLocalPdfPath(service, book)).rejects.toThrow('permission denied');
    expect(close).toHaveBeenCalledOnce();
    expect(invokeMock).not.toHaveBeenCalled();
  });

  it('keeps non-PDF questions unchanged', async () => {
    await expect(resolveLocalPdfPath(service, { ...book, format: 'EPUB' })).resolves.toBeUndefined();
  });

  beforeEach(() => {
    invokeMock.mockReset();
    channels.length = 0;
  });

  it.each([7, null])('quotes only the selected passage and its known page (%s)', (page) => {
    expect(buildPiPrompt('Why?', { page, selectedText: 'First line.\nSecond line.' }))
      .toBe(`Selected passage${page === null ? '' : ' (page 7)'}:\n> First line.\n> Second line.\n\nWhy?`);
  });

  it('preserves an unselected question verbatim, adding only an introductory PDF path', () => {
    const question = '  Explain this.\nKeep this formatting.  ';
    const context = { page: null, selectedText: '' };
    expect(buildPiPrompt(question, context)).toBe(question);
    expect(buildPiPrompt(question, { ...context, pdfPath }))
      .toBe(`PDF path: ${JSON.stringify(pdfPath)}\n\n${question}`);
  });

  it('uses a useful default question and bounds excerpt context', () => {
    const prompt = buildPiPrompt('', {
      page: null,
      selectedText: `start${'x'.repeat(20_000)}tail`,
    });

    expect(prompt).toContain('start');
    expect(prompt).not.toContain('tail');
    expect(prompt).toContain('[excerpt truncated by Marginalia]');
    expect(prompt).toContain('What does this passage mean?');
  });

  it('invokes the native session and prompt commands', async () => {
    invokeMock.mockResolvedValueOnce([]).mockResolvedValueOnce(undefined);

    await expect(listPiSessions()).resolves.toEqual([]);
    await expect(sendPiPrompt('/tmp/pi.sock', 'Question')).resolves.toBeUndefined();

    expect(invokeMock).toHaveBeenNthCalledWith(1, 'pi_host', expect.objectContaining({
      sshHost: null, request: { op: 'discover' },
    }));
    expect(invokeMock).toHaveBeenNthCalledWith(2, 'send_pi_prompt', {
      socketPath: '/tmp/pi.sock',
      message: 'Question',
    });
  });

  it('subscribes to assistant messages through a native channel', async () => {
    invokeMock.mockResolvedValue(undefined);
    const onEvent = vi.fn();

    await expect(
      subscribePiMessages('subscription-1', '/tmp/pi.sock', onEvent),
    ).resolves.toBeUndefined();

    expect(invokeMock).toHaveBeenCalledWith('subscribe_pi_messages', {
      subscriptionId: 'subscription-1',
      socketPath: '/tmp/pi.sock',
      onEvent: channels[0],
    });

    const event = { type: 'assistant' as const, content: 'Answer', timestamp: 42 };
    channels[0]?.onmessage?.(event);
    expect(onEvent).toHaveBeenCalledWith(event);

    await expect(unsubscribePiMessages('subscription-1')).resolves.toBeUndefined();
    expect(invokeMock).toHaveBeenLastCalledWith('unsubscribe_pi_messages', {
      subscriptionId: 'subscription-1',
    });
  });
});
