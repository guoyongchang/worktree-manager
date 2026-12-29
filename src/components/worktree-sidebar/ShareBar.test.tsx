import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { ShareBar } from './ShareBar';

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

vi.mock('@/lib/backend', () => ({
  getLastSharePort: vi.fn().mockResolvedValue(0),
  isTauri: () => typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window,
}));

describe('ShareBar', () => {
  const originalUserAgent = navigator.userAgent;

  afterEach(() => {
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: originalUserAgent,
    });
    delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
  });

  it('renders ngrok and LAN rows only for active sharing', () => {
    render(
      <ShareBar
        active
        urls={['https://192.168.1.8:3456']}
        ngrokUrl="https://demo.ngrok-free.app"
        password="secret12"
        ngrokLoading={false}
        connectedClients={[]}
        onToggleNgrok={vi.fn()}
        onStart={vi.fn()}
        onStop={vi.fn()}
        onUpdatePassword={vi.fn()}
        hasNgrokToken
      />
    );

    expect(screen.getByText('share.ngrokLabel')).toBeInTheDocument();
    expect(screen.getByText('share.lan')).toBeInTheDocument();
    expect(screen.queryByText('share.remoteLabel')).not.toBeInTheDocument();
    expect(screen.queryByText('share.wmsDisconnected')).not.toBeInTheDocument();
  });

  it.each([
    {
      label: 'renders admin warning on Windows Tauri in active ShareBar and ShareConfigDialog',
      userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
      hasTauri: true,
      expectedWarning: true,
    },
    {
      label: 'does not render admin warning on non-Windows Tauri (macOS)',
      userAgent: 'Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7)',
      hasTauri: true,
      expectedWarning: false,
    },
    {
      label: 'does not render admin warning on Windows outside Tauri (browser mode)',
      userAgent: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
      hasTauri: false,
      expectedWarning: false,
    },
  ])('$label', async ({ userAgent, hasTauri, expectedWarning }) => {
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: userAgent,
    });
    if (hasTauri) {
      (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};
    } else {
      delete (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__;
    }

    const assertWarning = () => {
      if (expectedWarning) {
        expect(screen.getByText('share.adminWarning')).toBeInTheDocument();
      } else {
        expect(screen.queryByText('share.adminWarning')).not.toBeInTheDocument();
      }
    };

    const { rerender } = render(
      <ShareBar
        active
        urls={['https://192.168.1.8:3456']}
        ngrokUrl={null}
        password="secret12"
        ngrokLoading={false}
        connectedClients={[]}
        onToggleNgrok={vi.fn()}
        onStart={vi.fn()}
        onStop={vi.fn()}
        onUpdatePassword={vi.fn()}
      />
    );

    assertWarning();

    // Also verify the ShareConfigDialog when opened in inactive mode
    rerender(
      <ShareBar
        active={false}
        urls={[]}
        ngrokUrl={null}
        password=""
        ngrokLoading={false}
        onStart={vi.fn()}
      />
    );

    fireEvent.click(screen.getByRole('button', { name: 'share.title' }));
    await waitFor(() => {
      expect(screen.getByText('share.shareSettings')).toBeInTheDocument();
    });
    assertWarning();
  });
});
