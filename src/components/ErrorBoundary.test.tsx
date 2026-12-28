import { fireEvent, render, screen, waitFor } from '@testing-library/react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

const copyTextMock = vi.hoisted(() => vi.fn(async (_text: string) => true));

vi.mock('react-i18next', () => ({
  useTranslation: () => ({
    t: (key: string) => key,
  }),
}));

vi.mock('../lib/clipboard', () => ({
  copyText: copyTextMock,
}));

import {
  buildIssueBody,
  buildIssueTitle,
  ErrorBoundary,
  maskSensitiveData,
  sanitizeUrlForReport,
} from './ErrorBoundary';

function ThrowWithSecret({ message }: { message: string }): never {
  throw new Error(message);
}

describe('ErrorBoundary redaction and reporting', () => {
  const originalLocation = window.location;

  beforeEach(() => {
    vi.clearAllMocks();
    vi.spyOn(console, 'error').mockImplementation(() => {});
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: new URL(
        'https://user:urlpass@tunnel.kirov-opensource.com/t/my-share/?session_id=sess-secret&route_token=rt-secret&token=tok-secret#pwd=hashpass',
      ),
    });
  });

  afterEach(() => {
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: originalLocation,
    });
    vi.restoreAllMocks();
  });

  it('redacts Bearer/Authorization headers, API keys, passwords, query params, and URL credentials', () => {
    const raw = [
      'Authorization: Bearer eyJhbGciOiJIUzI1NiJ9.payload.sig',
      'authorization=Basic dXNlcjpzZWNyZXQ=',
      'Bearer standalone-secret-token.123',
      'api_key=sk-proj-secret1234567890abcdef',
      '{"apiKey": "my-api-key-value", "password": "hunter2!password"}',
      'password=super_secret_pw',
      'https://alice:s3cr3t@example.com/ws?session_id=sid-999&route_token=rt-888&token=tok-777#pwd=p123',
      'Path: /Users/alice/repo and /home/bob/repo and C:\\Users\\charlie\\repo from 192.168.1.50',
    ].join('\n');

    const masked = maskSensitiveData(raw);

    expect(masked).not.toContain('eyJhbGciOiJIUzI1NiJ9');
    expect(masked).not.toContain('dXNlcjpzZWNyZXQ=');
    expect(masked).not.toContain('standalone-secret-token');
    expect(masked).not.toContain('sk-proj-secret1234567890abcdef');
    expect(masked).not.toContain('my-api-key-value');
    expect(masked).not.toContain('hunter2!password');
    expect(masked).not.toContain('super_secret_pw');
    expect(masked).not.toContain('alice:s3cr3t');
    expect(masked).not.toContain('sid-999');
    expect(masked).not.toContain('rt-888');
    expect(masked).not.toContain('tok-777');
    expect(masked).not.toContain('p123');
    expect(masked).not.toContain('/Users/alice/');
    expect(masked).not.toContain('/home/bob/');
    expect(masked).not.toContain('C:\\Users\\charlie\\');
    expect(masked).not.toContain('192.168.1.50');

    expect(masked).toContain('Authorization: Bearer [MASKED]');
    expect(masked).toContain('authorization=Basic [MASKED]');
    expect(masked).toContain('Bearer [MASKED]');
    expect(masked).toContain('api_key=[MASKED]');
    expect(masked).toContain('"apiKey": "[MASKED]"');
    expect(masked).toContain('"password": "[MASKED]"');
    expect(masked).toContain('https://[MASKED]@example.com/ws');
    expect(masked).toContain('session_id=[MASKED]');
    expect(masked).toContain('route_token=[MASKED]');
    expect(masked).toContain('token=[MASKED]');
    expect(masked).toContain('/Users/[MASKED]/');
    expect(masked).toContain('/home/[MASKED]/');
    expect(masked).toContain('C:\\Users\\[MASKED]\\');
    expect(masked).toContain('[MASKED_IP]');
  });

  it('strips query strings, hashes, and credentials from report URLs', () => {
    const clean = sanitizeUrlForReport(
      'https://alice:secret@tunnel.kirov-opensource.com/t/demo/?session_id=abc&foo=bar#pwd=xyz',
    );
    expect(clean).toBe('https://tunnel.kirov-opensource.com/t/demo/');

    const err = new Error('Crash with Bearer my-secret-jwt and api_key=sk-1234567890abcdef');
    const title = buildIssueTitle(err);
    const body = buildIssueBody(err, 'Error info token=tok_secret', {
      platform: 'MacIntel',
      userAgentOs: 'macOS',
      appVersion: '0.1.2',
      tauriVersion: 'N/A',
      language: 'en-US',
      screenResolution: '1920x1080',
    });

    expect(title).not.toContain('my-secret-jwt');
    expect(title).not.toContain('sk-1234567890abcdef');
    expect(body).not.toContain('urlpass');
    expect(body).not.toContain('sess-secret');
    expect(body).not.toContain('rt-secret');
    expect(body).not.toContain('tok-secret');
    expect(body).not.toContain('hashpass');
    expect(body).not.toContain('tok_secret');
    expect(body).toContain('| URL | https://tunnel.kirov-opensource.com/t/my-share/ |');
  });

  it('copies only the sanitized report when clicking Copy and redacts issue URL on Report Issue', async () => {
    const openSpy = vi.spyOn(window, 'open').mockImplementation(() => null);

    render(
      <ErrorBoundary>
        <ThrowWithSecret message="Failed auth Bearer jwt-top-secret at https://bob:pw123@example.com/api?route_token=rt-123" />
      </ErrorBoundary>,
    );

    expect(screen.getByText('error.crashTitle')).toBeInTheDocument();

    fireEvent.click(screen.getByRole('button', { name: 'error.copyInfo' }));

    await waitFor(() => {
      expect(copyTextMock).toHaveBeenCalledTimes(1);
    });
    const copiedReport = copyTextMock.mock.calls[0][0] as string;
    expect(copiedReport).not.toContain('jwt-top-secret');
    expect(copiedReport).not.toContain('bob:pw123');
    expect(copiedReport).not.toContain('rt-123');
    expect(copiedReport).not.toContain('urlpass');
    expect(copiedReport).not.toContain('sess-secret');
    expect(copiedReport).not.toContain('rt-secret');
    expect(copiedReport).not.toContain('tok-secret');
    expect(copiedReport).not.toContain('hashpass');
    expect(copiedReport).toContain('URL: https://tunnel.kirov-opensource.com/t/my-share/');
    expect(copiedReport).toContain('Bearer [MASKED]');
    expect(copiedReport).toContain('https://[MASKED]@example.com/api?route_token=[MASKED]');

    fireEvent.click(screen.getByRole('button', { name: 'error.reportIssue' }));
    expect(openSpy).toHaveBeenCalledTimes(1);
    const issueUrl = decodeURIComponent(openSpy.mock.calls[0][0] as string);
    expect(issueUrl).not.toContain('jwt-top-secret');
    expect(issueUrl).not.toContain('bob:pw123');
    expect(issueUrl).not.toContain('rt-123');
    expect(issueUrl).not.toContain('sess-secret');
    expect(issueUrl).not.toContain('hashpass');
  });
});
