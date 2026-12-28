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

  it('does not render the obsolete admin warning on Windows Tauri (asInvoker)', async () => {
    Object.defineProperty(navigator, 'userAgent', {
      configurable: true,
      value: 'Mozilla/5.0 (Windows NT 10.0; Win64; x64)',
    });
    (window as unknown as Record<string, unknown>).__TAURI_INTERNALS__ = {};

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

    expect(screen.queryByText('share.adminWarning')).not.toBeInTheDocument();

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
    expect(screen.queryByText('share.adminWarning')).not.toBeInTheDocument();
  });
});
