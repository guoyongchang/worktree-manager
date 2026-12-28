import { isTauri } from '../lib/backend';

export type MirrorUrlValidationResult =
  | { valid: true; normalizedUrl: string }
  | { valid: false; error: string };

interface ParsedSemver {
  major: number;
  minor: number;
  patch: number;
  prerelease: Array<number | string>;
}

const SEMVER_RE =
  /^[vV]?(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-([0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*))?(?:\+[0-9A-Za-z-]+(?:\.[0-9A-Za-z-]+)*)?$/;

const IPV4_DOTTED_RE = /^(\d{1,3})\.(\d{1,3})\.(\d{1,3})\.(\d{1,3})$/;

function parseIpv4Octets(host: string): [number, number, number, number] | null {
  const match = IPV4_DOTTED_RE.exec(host);
  if (!match) return null;
  const octets = [
    Number(match[1]),
    Number(match[2]),
    Number(match[3]),
    Number(match[4]),
  ];
  if (octets.some((n) => !Number.isInteger(n) || n < 0 || n > 255)) {
    return null;
  }
  return [octets[0], octets[1], octets[2], octets[3]];
}

function isForbiddenIpv4(octets: [number, number, number, number]): boolean {
  const [a, b] = octets;
  if (a === 0) return true; // 0.0.0.0/8 ("this network")
  if (a === 10) return true; // 10.0.0.0/8 (private)
  if (a === 100 && b >= 64 && b <= 127) return true; // 100.64.0.0/10 (CGNAT)
  if (a === 127) return true; // 127.0.0.0/8 (loopback)
  if (a === 169 && b === 254) return true; // 169.254.0.0/16 (link-local)
  if (a === 172 && b >= 16 && b <= 31) return true; // 172.16.0.0/12 (private)
  if (a === 192 && b === 168) return true; // 192.168.0.0/16 (private)
  if (a >= 224) return true; // multicast / reserved / broadcast
  return false;
}

function parseIpv6Words(rawAddr: string): number[] | null {
  if (!rawAddr || rawAddr.includes('%')) return null;

  let addr = rawAddr.toLowerCase();
  let embeddedIpv4Words: [number, number] | null = null;

  const lastColon = addr.lastIndexOf(':');
  if (lastColon !== -1 && addr.slice(lastColon + 1).includes('.')) {
    const ipv4 = parseIpv4Octets(addr.slice(lastColon + 1));
    if (!ipv4) return null;
    embeddedIpv4Words = [
      (ipv4[0] << 8) | ipv4[1],
      (ipv4[2] << 8) | ipv4[3],
    ];
    addr = addr.slice(0, lastColon);
    if (addr.endsWith(':')) {
      // Preserve double-colon marker like `::127.0.0.1` -> `::`
      addr += ':';
    }
  }

  const doubleColonParts = addr.split('::');
  if (doubleColonParts.length > 2) return null;

  const parseGroups = (part: string): number[] | null => {
    if (!part) return [];
    const groups = part.split(':');
    const out: number[] = [];
    for (const g of groups) {
      if (!/^[0-9a-f]{1,4}$/.test(g)) return null;
      out.push(parseInt(g, 16));
    }
    return out;
  };

  const targetWords = embeddedIpv4Words ? 6 : 8;
  let words: number[];

  if (doubleColonParts.length === 2) {
    const left = parseGroups(doubleColonParts[0]);
    const right = parseGroups(doubleColonParts[1]);
    if (!left || !right) return null;
    const missing = targetWords - (left.length + right.length);
    if (missing < 1) return null;
    words = [...left, ...new Array<number>(missing).fill(0), ...right];
  } else {
    const all = parseGroups(addr);
    if (!all || all.length !== targetWords) return null;
    words = all;
  }

  if (embeddedIpv4Words) {
    words.push(embeddedIpv4Words[0], embeddedIpv4Words[1]);
  }
  return words.length === 8 ? words : null;
}

function isForbiddenIpv6(words: number[]): boolean {
  const isAllZeroPrefix = (count: number) =>
    words.slice(0, count).every((w) => w === 0);

  // Unspecified ::
  if (isAllZeroPrefix(8)) return true;
  // Loopback ::1
  if (isAllZeroPrefix(7) && words[7] === 1) return true;
  // Link-local fe80::/10
  if ((words[0] & 0xffc0) === 0xfe80) return true;
  // Unique-local fc00::/7
  if ((words[0] & 0xfe00) === 0xfc00) return true;
  // Multicast ff00::/8
  if ((words[0] & 0xff00) === 0xff00) return true;

  // IPv4-mapped IPv6 ::ffff:0:0/96
  if (isAllZeroPrefix(5) && words[5] === 0xffff) {
    return isForbiddenIpv4([
      words[6] >> 8,
      words[6] & 0xff,
      words[7] >> 8,
      words[7] & 0xff,
    ]);
  }

  // IPv4-compatible IPv6 ::/96 (excluding :: and ::1 already caught above)
  if (isAllZeroPrefix(6)) {
    return isForbiddenIpv4([
      words[6] >> 8,
      words[6] & 0xff,
      words[7] >> 8,
      words[7] & 0xff,
    ]);
  }

  // IPv4-translated ::ffff:0:0:0/96
  if (isAllZeroPrefix(4) && words[4] === 0xffff && words[5] === 0) {
    return isForbiddenIpv4([
      words[6] >> 8,
      words[6] & 0xff,
      words[7] >> 8,
      words[7] & 0xff,
    ]);
  }

  // NAT64 64:ff9b::/96 and local-use 64:ff9b:1::/48
  if (words[0] === 0x0064 && words[1] === 0xff9b) {
    if (words[2] === 0x0001) return true;
    if (words[2] === 0 && words[3] === 0 && words[4] === 0 && words[5] === 0) {
      return isForbiddenIpv4([
        words[6] >> 8,
        words[6] & 0xff,
        words[7] >> 8,
        words[7] & 0xff,
      ]);
    }
  }

  // 6to4 2002::/16 carrying embedded IPv4
  if (words[0] === 0x2002) {
    return isForbiddenIpv4([
      words[1] >> 8,
      words[1] & 0xff,
      words[2] >> 8,
      words[2] & 0xff,
    ]);
  }

  return false;
}

/**
 * Validate a mirror URL prefix for the updater.
 * Requires https://, no embedded credentials, no query/hash, and rejects
 * localhost/*.localhost/*.local/*.internal plus loopback, private, link-local,
 * CGNAT, unique-local, unspecified, and IPv4-mapped IPv6 addresses.
 */
export function validateMirrorUrl(rawUrl: string): MirrorUrlValidationResult {
  if (typeof rawUrl !== 'string') {
    return { valid: false, error: 'Mirror URL must be a string' };
  }
  const trimmed = rawUrl.trim();
  if (!trimmed || /\s/.test(trimmed)) {
    return { valid: false, error: 'Mirror URL is invalid' };
  }

  let parsed: URL;
  try {
    parsed = new URL(trimmed);
  } catch {
    return { valid: false, error: 'Mirror URL is invalid' };
  }

  if (parsed.protocol !== 'https:') {
    return { valid: false, error: 'Mirror URL must use https://' };
  }

  const afterScheme = trimmed.slice('https://'.length);
  const authority = afterScheme.split(/[/?#]/)[0] ?? '';
  if (parsed.username !== '' || parsed.password !== '' || authority.includes('@')) {
    return { valid: false, error: 'Mirror URL must not contain credentials' };
  }

  if (parsed.search !== '' || parsed.hash !== '') {
    return { valid: false, error: 'Mirror URL must not contain query parameters or fragments' };
  }

  const rawHostname = parsed.hostname.toLowerCase();
  const host = rawHostname.replace(/\.+$/, '');
  if (!host) {
    return { valid: false, error: 'Mirror URL must include a valid host' };
  }

  if (
    host === 'localhost' ||
    host.endsWith('.localhost') ||
    host === 'local' ||
    host.endsWith('.local') ||
    host === 'internal' ||
    host.endsWith('.internal')
  ) {
    return { valid: false, error: 'Local and internal mirror hosts are not allowed' };
  }

  if (host.startsWith('[') && host.endsWith(']')) {
    const words = parseIpv6Words(host.slice(1, -1));
    if (!words || isForbiddenIpv6(words)) {
      return { valid: false, error: 'Private, loopback, or reserved IPv6 mirror hosts are not allowed' };
    }
  } else if (host.includes(':')) {
    return { valid: false, error: 'Mirror URL host is invalid' };
  } else {
    const ipv4 = parseIpv4Octets(host);
    if (ipv4 && isForbiddenIpv4(ipv4)) {
      return { valid: false, error: 'Private, loopback, or reserved IPv4 mirror hosts are not allowed' };
    }
    if (/^\d+$/.test(host) || /^0x[0-9a-f]+$/i.test(host)) {
      return { valid: false, error: 'Numeric IP mirror hosts are not allowed' };
    }
  }

  const normalizedUrl = parsed.href.endsWith('/') ? parsed.href : `${parsed.href}/`;
  return { valid: true, normalizedUrl };
}

export function isValidMirrorUrl(rawUrl: string): boolean {
  return validateMirrorUrl(rawUrl).valid;
}

export function parseSemver(version: string): ParsedSemver | null {
  if (typeof version !== 'string') return null;
  const trimmed = version.trim();
  const match = SEMVER_RE.exec(trimmed);
  if (!match) return null;

  const major = Number(match[1]);
  const minor = Number(match[2]);
  const patch = Number(match[3]);
  if (!Number.isSafeInteger(major) || !Number.isSafeInteger(minor) || !Number.isSafeInteger(patch)) {
    return null;
  }

  const prerelease: Array<number | string> = [];
  if (match[4]) {
    const parts = match[4].split('.');
    for (const part of parts) {
      if (/^\d+$/.test(part)) {
        if (part.length > 1 && part.startsWith('0')) {
          return null; // SemVer 2.0.0 forbids leading zeroes on numeric prerelease identifiers
        }
        const num = Number(part);
        if (!Number.isSafeInteger(num)) return null;
        prerelease.push(num);
      } else {
        prerelease.push(part);
      }
    }
  }

  return { major, minor, patch, prerelease };
}

/**
 * Compare two SemVer 2.0.0 strings.
 * Returns >0 if a > b, <0 if a < b, 0 if equal, or null if either is invalid.
 */
export function compareSemver(a: string, b: string): number | null {
  const va = parseSemver(a);
  const vb = parseSemver(b);
  if (!va || !vb) return null;

  if (va.major !== vb.major) return va.major - vb.major;
  if (va.minor !== vb.minor) return va.minor - vb.minor;
  if (va.patch !== vb.patch) return va.patch - vb.patch;

  const aPre = va.prerelease;
  const bPre = vb.prerelease;
  if (aPre.length === 0 && bPre.length === 0) return 0;
  if (aPre.length === 0) return 1; // Release > pre-release
  if (bPre.length === 0) return -1;

  const len = Math.min(aPre.length, bPre.length);
  for (let i = 0; i < len; i++) {
    const ai = aPre[i];
    const bi = bPre[i];
    if (ai === bi) continue;

    const aNum = typeof ai === 'number';
    const bNum = typeof bi === 'number';
    if (aNum && bNum) return ai - bi;
    if (aNum !== bNum) return aNum ? -1 : 1; // Numeric < alphanumeric
    return (ai as string) < (bi as string) ? -1 : 1;
  }

  return aPre.length - bPre.length;
}

/**
 * Strict anti-downgrade SemVer comparison: returns true only when
 * both versions are valid SemVer and `latest > current`.
 */
export function isNewerVersion(latest: string, current: string): boolean {
  const cmp = compareSemver(latest, current);
  return cmp !== null && cmp > 0;
}

/**
 * Check if an update is available.
 * Returns the Update object if available, null otherwise.
 * UI presentation is handled by the useUpdater hook and UpdaterDialogs components.
 */
export async function checkUpdateAvailable() {
  if (!isTauri()) return null;
  try {
    const { check } = await import('@tauri-apps/plugin-updater');
    return await check();
  } catch (error) {
    console.error('Failed to check for updates:', error);
    return null;
  }
}
