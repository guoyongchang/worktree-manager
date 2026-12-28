import { createElement } from 'react';
import { act, fireEvent, render, renderHook, screen, waitFor } from '@testing-library/react';
import { beforeEach, describe, expect, it, vi } from 'vitest';

const callBackend = vi.hoisted(() => vi.fn());
const tauriCheck = vi.hoisted(() => vi.fn());

vi.mock('../lib/backend', () => ({
  isTauri: () => true,
  callBackend,
}));

vi.mock('@tauri-apps/plugin-updater', () => ({
  check: tauriCheck,
}));

vi.mock('@tauri-apps/api/event', () => ({
  listen: vi.fn(async () => vi.fn()),
}));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

import { useUpdater } from '../hooks/useUpdater';
import { UpdateCheckerDialog } from '../components/UpdateCheckerDialog';
import { compareSemver, isNewerVersion, isValidMirrorUrl, validateMirrorUrl } from './updater';

describe('updater security utilities', () => {
  describe('validateMirrorUrl / isValidMirrorUrl', () => {
    it('accepts valid public https mirror URLs and normalizes trailing slash', () => {
      expect(validateMirrorUrl('https://gh-proxy.org')).toEqual({
        valid: true,
        normalizedUrl: 'https://gh-proxy.org/',
      });
      expect(validateMirrorUrl('https://mirror.example.com:8443/gh/')).toEqual({
        valid: true,
        normalizedUrl: 'https://mirror.example.com:8443/gh/',
      });
      expect(isValidMirrorUrl('https://1.1.1.1/')).toBe(true);
      expect(isValidMirrorUrl('https://172.15.0.1/')).toBe(true);
      expect(isValidMirrorUrl('https://172.32.0.1/')).toBe(true);
      expect(isValidMirrorUrl('https://100.63.255.1/')).toBe(true);
      expect(isValidMirrorUrl('https://100.128.0.1/')).toBe(true);
      expect(isValidMirrorUrl('https://[2606:4700:4700::1111]/')).toBe(true);
    });

    it('rejects non-https schemes, malformed URLs, and query/fragment', () => {
      expect(isValidMirrorUrl('')).toBe(false);
      expect(isValidMirrorUrl('not-a-url')).toBe(false);
      expect(isValidMirrorUrl('http://gh-proxy.org/')).toBe(false);
      expect(isValidMirrorUrl('ftp://gh-proxy.org/')).toBe(false);
      expect(isValidMirrorUrl('javascript:alert(1)')).toBe(false);
      expect(isValidMirrorUrl('https://gh-proxy.org/?redirect=evil')).toBe(false);
      expect(isValidMirrorUrl('https://gh-proxy.org/#frag')).toBe(false);
    });

    it('rejects embedded credentials', () => {
      expect(isValidMirrorUrl('https://user:pass@gh-proxy.org/')).toBe(false);
      expect(isValidMirrorUrl('https://token@gh-proxy.org/')).toBe(false);
      expect(isValidMirrorUrl('https://@gh-proxy.org/')).toBe(false);
    });

    it('rejects localhost, *.localhost, *.local, and *.internal hosts', () => {
      expect(isValidMirrorUrl('https://localhost/')).toBe(false);
      expect(isValidMirrorUrl('https://localhost:8443/')).toBe(false);
      expect(isValidMirrorUrl('https://localhost./')).toBe(false);
      expect(isValidMirrorUrl('https://api.localhost/')).toBe(false);
      expect(isValidMirrorUrl('https://printer.local/')).toBe(false);
      expect(isValidMirrorUrl('https://metadata.internal/')).toBe(false);
    });

    it('rejects loopback, private, link-local, CGNAT, and unspecified IPv4 addresses', () => {
      const blocked = [
        'https://127.0.0.1/',
        'https://127.1.2.3:8080/',
        'https://127.1/',
        'https://2130706433/',
        'https://0x7f000001/',
        'https://10.0.0.1/',
        'https://172.16.0.1/',
        'https://172.31.255.254/',
        'https://192.168.1.1/',
        'https://169.254.169.254/',
        'https://100.64.0.1/',
        'https://100.127.255.254/',
        'https://0.0.0.0/',
      ];
      for (const url of blocked) {
        expect(isValidMirrorUrl(url), `expected ${url} to be rejected`).toBe(false);
      }
    });

    it('rejects loopback, link-local, unique-local, unspecified, and IPv4-mapped IPv6 addresses', () => {
      const blocked = [
        'https://[::1]/',
        'https://[0:0:0:0:0:0:0:1]/',
        'https://[::]/',
        'https://[fe80::1]/',
        'https://[febf::1]/',
        'https://[fc00::1]/',
        'https://[fd12:3456:789a::1]/',
        'https://[::ffff:127.0.0.1]/',
        'https://[::ffff:10.0.0.1]/',
        'https://[::ffff:172.16.0.1]/',
        'https://[::ffff:192.168.1.1]/',
        'https://[::ffff:169.254.169.254]/',
        'https://[::ffff:100.64.0.1]/',
        'https://[::ffff:0.0.0.0]/',
        'https://[::127.0.0.1]/',
      ];
      for (const url of blocked) {
        expect(isValidMirrorUrl(url), `expected ${url} to be rejected`).toBe(false);
      }
    });
  });

  describe('isNewerVersion / compareSemver', () => {
    it('returns true only when latest > current strictly', () => {
      expect(isNewerVersion('0.1.3', '0.1.2')).toBe(true);
      expect(isNewerVersion('v0.2.0', '0.1.9')).toBe(true);
      expect(isNewerVersion('1.0.0', '0.9.99')).toBe(true);
      expect(isNewerVersion('0.1.10', '0.1.2')).toBe(true);
      expect(isNewerVersion('1.0.0', '1.0.0-rc.1')).toBe(true);
      expect(isNewerVersion('1.0.0-beta.11', '1.0.0-beta.2')).toBe(true);
      expect(isNewerVersion('1.0.0-alpha', '1.0.0-1')).toBe(true);
      expect(isNewerVersion('1.0.0-alpha.1', '1.0.0-alpha')).toBe(true);
    });

    it('rejects equal, older, and malformed versions (anti-downgrade)', () => {
      expect(isNewerVersion('0.1.2', '0.1.2')).toBe(false);
      expect(isNewerVersion('v0.1.2', '0.1.2')).toBe(false);
      expect(isNewerVersion('1.0.0+build.2', '1.0.0+build.1')).toBe(false);
      expect(isNewerVersion('0.1.1', '0.1.2')).toBe(false);
      expect(isNewerVersion('0.0.9', '0.1.0')).toBe(false);
      expect(isNewerVersion('1.0.0-rc.1', '1.0.0')).toBe(false);
      expect(isNewerVersion('', '0.1.2')).toBe(false);
      expect(isNewerVersion('invalid', '0.1.2')).toBe(false);
      expect(isNewerVersion('0.2', '0.1.2')).toBe(false);
      expect(isNewerVersion('01.0.0', '0.1.2')).toBe(false);
      expect(isNewerVersion('1.0.0-01', '1.0.0-0')).toBe(false);
      expect(compareSemver('bad', '1.0.0')).toBeNull();
    });
  });
});

describe('useUpdater mirror validation and anti-downgrade', () => {
  beforeEach(() => {
    vi.clearAllMocks();
    tauriCheck.mockResolvedValue(null);
  });

  it('prevents adding unsafe custom mirror URLs', async () => {
    const { result } = renderHook(() => useUpdater());

    await expect(
      result.current.addCustomMirror('evil', 'http://127.0.0.1:8080/'),
    ).rejects.toThrow();
    await expect(
      result.current.addCustomMirror('cred', 'https://user:pass@mirror.example.com/'),
    ).rejects.toThrow();
    expect(callBackend).not.toHaveBeenCalledWith('save_custom_mirrors', expect.anything());
  });

  it('treats older or equal mirror versions as up-to-date and never triggers downgrade', async () => {
    callBackend.mockImplementation(async (cmd: string) => {
      if (cmd === 'test_mirror_speed') {
        return [
          {
            name: 'unsafe',
            url: 'http://127.0.0.1:9999/',
            bytes_downloaded: 1000,
            speed_mbps: 99,
            ping_ms: 1,
            available: true,
          },
          {
            name: 'gh-proxy.org',
            url: 'https://gh-proxy.org/',
            bytes_downloaded: 1000,
            speed_mbps: 5,
            ping_ms: 20,
            available: true,
          },
        ];
      }
      if (cmd === 'check_mirror_update') {
        return {
          version: '0.1.1',
          current_version: '0.1.2',
          pub_date: '2026-01-01T00:00:00Z',
          notes: 'old release',
        };
      }
      return undefined;
    });

    const { result } = renderHook(() => useUpdater());
    act(() => {
      result.current.openCheckerDialog();
    });

    await waitFor(() => {
      expect(result.current.mirrorStatus).toBe('up-to-date');
    });
    expect(result.current.selectedMirror?.url).toBe('https://gh-proxy.org/');
    expect(callBackend).toHaveBeenCalledWith('check_mirror_update', {
      mirrorUrl: 'https://gh-proxy.org/',
    });
    expect(result.current.updateInfo).toBeNull();

    // Switching to another mirror that returns a newer version marks available
    callBackend.mockResolvedValueOnce({
      version: '0.1.3',
      current_version: '0.1.2',
      pub_date: '2026-02-01T00:00:00Z',
      notes: 'new release',
    });
    await act(async () => {
      await result.current.selectMirror({
        name: 'ghproxy.net',
        url: 'https://ghproxy.net/',
        builtin: true,
      });
    });
    expect(result.current.mirrorStatus).toBe('available');
    expect(result.current.updateInfo?.version).toBe('0.1.3');
  });

  it('rejects invalid mirror URL in selectMirror without calling backend', async () => {
    const { result } = renderHook(() => useUpdater());

    await act(async () => {
      await result.current.selectMirror({
        name: 'bad',
        url: 'https://localhost:8443/',
        builtin: false,
      });
    });

    expect(result.current.mirrorStatus).toBe('error');
    expect(callBackend).not.toHaveBeenCalled();
  });
});

describe('UpdateCheckerDialog custom mirror validation', () => {
  it('blocks adding an invalid mirror URL and shows an error', async () => {
    const onAddCustomMirror = vi.fn().mockResolvedValue(undefined);
    const onTestSpeed = vi.fn();

    render(
      createElement(UpdateCheckerDialog, {
        open: true,
        onOpenChange: vi.fn(),
        officialStatus: 'up-to-date',
        mirrorStatus: 'up-to-date',
        updateInfo: null,
        mirrorVersion: null,
        officialError: '',
        mirrorError: '',
        onOfficialDownload: vi.fn(),
        onMirrorDownload: vi.fn(),
        mirrorTestResults: [
          {
            name: 'gh-proxy.org',
            url: 'https://gh-proxy.org/',
            bytes_downloaded: 1000,
            speed_mbps: 2,
            ping_ms: 25,
            available: true,
          },
        ],
        selectedMirror: { name: 'gh-proxy.org', url: 'https://gh-proxy.org/', builtin: true },
        speedTesting: false,
        onTestSpeed: onTestSpeed,
        onAddCustomMirror: onAddCustomMirror,
        onRemoveCustomMirror: vi.fn(),
        onSelectMirror: vi.fn(),
        onSpeedTestSingle: vi.fn(),
      }),
    );

    fireEvent.click(screen.getByRole('button', { name: /updater\.bestMirror/i }));
    fireEvent.change(screen.getByPlaceholderText('updater.mirrorName'), {
      target: { value: 'local-ssrf' },
    });
    fireEvent.change(screen.getByPlaceholderText('updater.mirrorUrl'), {
      target: { value: 'https://169.254.169.254/' },
    });

    fireEvent.click(screen.getByRole('button', { name: 'updater.addMirror' }));

    expect(await screen.findByRole('alert')).toBeInTheDocument();
    expect(onAddCustomMirror).not.toHaveBeenCalled();
    expect(onTestSpeed).not.toHaveBeenCalled();

    // Replacing with a valid HTTPS URL clears the error and submits normalized URL
    fireEvent.change(screen.getByPlaceholderText('updater.mirrorUrl'), {
      target: { value: 'https://mirror.example.com/gh' },
    });
    fireEvent.click(screen.getByRole('button', { name: 'updater.addMirror' }));

    await waitFor(() => {
      expect(onAddCustomMirror).toHaveBeenCalledWith('local-ssrf', 'https://mirror.example.com/gh/');
    });
    expect(screen.queryByRole('alert')).not.toBeInTheDocument();
    expect(onTestSpeed).toHaveBeenCalledTimes(1);
  });
});
