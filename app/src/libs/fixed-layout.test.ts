import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { FixedLayout } from 'foliate-js/fixed-layout.js';

beforeEach(() => {
  // Grouping does not need browser layout or resize notifications.
  vi.stubGlobal('ResizeObserver', class {
    observe() {}
    disconnect() {}
  });
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('fixed-layout centered sections', () => {
  it.each(['ltr', 'rtl'])('preserves consecutive centered pages in %s auto spreads', (dir) => {
    const sections = [
      { pageSpread: 'center' },
      { pageSpread: 'center' },
      { pageSpread: 'center' },
      {},
      {},
    ];
    const renderer = new FixedLayout();
    renderer.open({ dir, rendition: { spread: 'auto' }, sections });

    for (let index = 0; index < 3; index++) {
      expect(renderer.getSpreadOf(sections[index])).toEqual({ index, side: 'center' });
    }
    expect(renderer.getSpreadOf(sections[3])).toEqual({
      index: 3,
      side: dir === 'rtl' ? 'right' : 'left',
    });
    expect(renderer.getSpreadOf(sections[4])).toEqual({
      index: 3,
      side: dir === 'rtl' ? 'left' : 'right',
    });
  });
});
