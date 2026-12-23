import { create } from 'zustand';
import { persist } from 'zustand/middleware';
import {
  DEFAULT_PI_MODEL,
  DEFAULT_PI_THINKING,
  PI_THINKING_LEVELS,
  type PiConnection,
  type PiThinkingLevel,
} from '@/services/pi/bridge';

export const PI_BOOK_FOLDER_KEY_PREFIX = 'marginalia-pi-folder:';
export const PI_LAST_FOLDER_KEY = 'marginalia-pi-last-folder';
export const PI_START_MODEL_KEY = 'marginalia-pi-start-model';
export const PI_START_THINKING_KEY = 'marginalia-pi-start-thinking';

export function bookFolderStorageKey(bookId: string): string {
  return `${PI_BOOK_FOLDER_KEY_PREFIX}${bookId}`;
}

function startupPreferences() {
  const thinking = localStorage.getItem(PI_START_THINKING_KEY);
  return {
    folderPath: localStorage.getItem(PI_LAST_FOLDER_KEY) ?? '',
    startModel: localStorage.getItem(PI_START_MODEL_KEY)?.trim() || DEFAULT_PI_MODEL,
    startThinking: PI_THINKING_LEVELS.find((level) => level === thinking) ?? DEFAULT_PI_THINKING,
  };
}

// Some v3 snapshots still have inline settings. Never replace a newer per-key value.
function restoreInlinePreferences(state: Partial<ChatState> & { bookFolders?: Record<string, string> }) {
  const restore = (key: string, value: unknown) => {
    if (typeof value === 'string' && value && localStorage.getItem(key) === null) {
      localStorage.setItem(key, value);
    }
  };
  for (const [id, folder] of Object.entries(state.bookFolders ?? {})) {
    restore(bookFolderStorageKey(id), folder);
  }
  restore(PI_LAST_FOLDER_KEY, state.folderPath);
  if (typeof state.startModel === 'string') restore(PI_START_MODEL_KEY, state.startModel.trim());
  restore(PI_START_THINKING_KEY, PI_THINKING_LEVELS.find((level) => level === state.startThinking));
}

export interface ChatContext {
  bookKey: string;
  selectedText: string;
  chapterTitle: string;
  bookTitle: string;
  bookAuthor: string;
  page: number | null;
}

interface ChatState {
  isOpen: boolean;
  isPinned: boolean;
  panelWidth: number;
  pendingContext: ChatContext | null;
  bookKey: string | null;

  bookTitle: string;
  bookAuthor: string;
  currentChapter: string;
  currentPage: number | null;
  selectedSocketPath: string;
  connection: PiConnection;
  setConnection: (connection: PiConnection) => void;
  folderPath: string;
  startModel: string;
  startThinking: PiThinkingLevel;
  getBookFolder: (bookId: string | null) => string;
  setBookFolder: (bookId: string | null, folder: string) => void;
  setStartModel: (model: string) => void;
  setStartThinking: (thinking: PiThinkingLevel) => void;
  syncStartupPreferences: () => void;

  togglePanel: (bookKey: string) => void;
  reconcileBooks: (bookKeys: string[]) => void;
  setOpen: (open: boolean) => void;
  setPinned: (pinned: boolean) => void;
  setPanelWidth: (width: number) => void;
  setPendingContext: (ctx: ChatContext | null) => void;
  updateBookContext: (title: string, author: string, chapter: string, page: number | null) => void;
  setSelectedSocketPath: (path: string) => void;
}

type PersistedChatState = Pick<ChatState,
  'isOpen' | 'isPinned' | 'panelWidth' | 'selectedSocketPath' | 'connection'
>;

// Only writes to the shared chat snapshot should pass through persist. Window-local
// updates and preferences with their own storage keys must leave that snapshot alone.
export const useChatStore = create<ChatState, [['zustand/persist', PersistedChatState]]>(
  (setLocal, getState, api) => persist<ChatState, [], [], PersistedChatState>(
    (set, get) => ({
      isOpen: false,
      isPinned: false,
      panelWidth: 380,
      pendingContext: null,
      bookKey: null,

      bookTitle: '',
      bookAuthor: '',
      currentChapter: '',
      currentPage: null,
      selectedSocketPath: '',
      connection: { mode: 'local', host: '' },
      setConnection: (connection) => set({ connection, selectedSocketPath: '' }),
      folderPath: '',
      startModel: DEFAULT_PI_MODEL,
      startThinking: DEFAULT_PI_THINKING,
      getBookFolder: (bookId) => {
        if (typeof localStorage === 'undefined') return '';
        const saved = bookId ? localStorage.getItem(bookFolderStorageKey(bookId)) : null;
        return saved ?? get().folderPath;
      },
      setBookFolder: (bookId, folderPath) => {
        if (bookId) localStorage.setItem(bookFolderStorageKey(bookId), folderPath);
        localStorage.setItem(PI_LAST_FOLDER_KEY, folderPath);
        setLocal({ folderPath });
      },
      setStartModel: (startModel) => {
        localStorage.setItem(PI_START_MODEL_KEY, startModel);
        setLocal({ startModel });
      },
      setStartThinking: (startThinking) => {
        localStorage.setItem(PI_START_THINKING_KEY, startThinking);
        setLocal({ startThinking });
      },
      syncStartupPreferences: () => setLocal(startupPreferences()),

      togglePanel: (bookKey) => set((s) => ({
        bookKey, isOpen: s.bookKey !== bookKey || !s.isOpen,
        pendingContext: s.pendingContext?.bookKey === bookKey ? s.pendingContext : null,
      })),
      reconcileBooks: (keys) => setLocal((s) => ({
        bookKey: s.bookKey && keys.includes(s.bookKey) ? s.bookKey : keys.length === 1 ? keys[0]! : null,
        pendingContext: s.pendingContext && keys.includes(s.pendingContext.bookKey) ? s.pendingContext : null,
      })),
      setOpen: (open) => set({ isOpen: open }),
      setPinned: (pinned) => set({ isPinned: pinned }),
      setPanelWidth: (width) => set({ panelWidth: width }),
      setPendingContext: (ctx) => setLocal((s) => ({ pendingContext: ctx, bookKey: ctx?.bookKey ?? s.bookKey })),
      updateBookContext: (title, author, chapter, page) =>
        setLocal({ bookTitle: title, bookAuthor: author, currentChapter: chapter, currentPage: page }),
      setSelectedSocketPath: (path) => set({ selectedSocketPath: path }),
    }),
    {
      name: 'marginalia-chat',
      version: 3,
      // All versions use the same allowlist in merge and partialize.
      migrate: (state) => state as PersistedChatState,
      merge: (persistedState, currentState) => {
        const state = (persistedState ?? {}) as Partial<ChatState>;
        restoreInlinePreferences(state);
        return {
          ...currentState,
          ...startupPreferences(),
          ...chatSnapshot({ ...currentState, ...state }),
        };
      },
      partialize: chatSnapshot,
    },
  )(setLocal, getState, api),
);

function chatSnapshot({ isOpen, isPinned, panelWidth, selectedSocketPath, connection }: ChatState) {
  return { isOpen, isPinned, panelWidth, selectedSocketPath, connection };
}
