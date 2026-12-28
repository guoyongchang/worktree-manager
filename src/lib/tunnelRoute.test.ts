import { beforeEach, describe, expect, it, vi } from 'vitest';
import {
  clearTunnelRouteForTests,
  discoverTunnelRoutes,
  ensureTunnelRoute,
  getRoutedApiBase,
  getRoutedWebSocketUrl,
  getTunnelRoute,
  hasSelectableRoutePeers,
  isValidTunnelUrl,
  measurePeerMedianLatency,
  selectBestMeasuredPeer,
  selectTunnelRoute,
  setTunnelRouteForTests,
  shouldUseTunnelRouteSelection,
  type PeerCandidate,
  type PeerMeasurement,
  type TunnelRouteDiscovery,
} from './tunnelRoute';

describe('tunnelRoute', () => {
  beforeEach(() => {
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    sessionStorage.clear();
    clearTunnelRouteForTests();
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: new URL('https://tunnel.kirov-opensource.com/t/bliss-kind-drift/'),
    });
  });

  it('selects the measured peer with the lowest combined score', () => {
    const peers: PeerCandidate[] = [
      {
        id: 'eu-1',
        public_base_url: 'https://eu-1.tunnel.kirov-opensource.com',
        public_ws_url: 'wss://eu-1.tunnel.kirov-opensource.com',
        probe_url: 'https://eu-1.tunnel.kirov-opensource.com/_wms/probe',
        desktop_rtt_ms: 80,
        load_score: 0,
        weight: 0,
      },
      {
        id: 'us-1',
        public_base_url: 'https://us-1.tunnel.kirov-opensource.com',
        public_ws_url: 'wss://us-1.tunnel.kirov-opensource.com',
        probe_url: 'https://us-1.tunnel.kirov-opensource.com/_wms/probe',
        desktop_rtt_ms: 220,
        load_score: 0,
        weight: 0,
      },
    ];
    const measurements: PeerMeasurement[] = [
      { peer_id: 'eu-1', browser_rtt_ms: 80, ok: true },
      { peer_id: 'us-1', browser_rtt_ms: 20, ok: true },
    ];
    expect(selectBestMeasuredPeer(peers, measurements)?.id).toBe('eu-1');
  });

  it('returns selected peer API and websocket bases without changing window origin', () => {
    setTunnelRouteForTests({
      subdomain: 'bliss-kind-drift',
      selected_peer_id: 'eu-1',
      api_base_url: 'https://eu-1.tunnel.kirov-opensource.com:8443/t/bliss-kind-drift/api',
      ws_base_url: 'wss://eu-1.tunnel.kirov-opensource.com:8443/t/bliss-kind-drift/ws',
      route_token: 'route-token',
      expires_at: Date.now() + 600_000,
    });

    expect(window.location.origin).toBe('https://tunnel.kirov-opensource.com');
    expect(getRoutedApiBase()).toBe('https://eu-1.tunnel.kirov-opensource.com:8443/t/bliss-kind-drift/api');
    expect(getRoutedWebSocketUrl('sid')).toBe(
      'wss://eu-1.tunnel.kirov-opensource.com:8443/t/bliss-kind-drift/ws?session_id=sid&route_token=route-token',
    );
  });

  it('discovers route candidates through the center API while on a tunneled URL', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        route_session_id: 'rts_center',
        subdomain: 'bliss-kind-drift',
        route_token: 'route-token',
        peers: [],
      }),
    });
    vi.stubGlobal('fetch', fetchMock);

    const discovery = await discoverTunnelRoutes(5);

    expect(discovery?.subdomain).toBe('bliss-kind-drift');
    expect(fetchMock).toHaveBeenCalledWith(
      '/api/tunnel/route/bliss-kind-drift',
      { headers: { 'X-Session-Id': '' } },
    );
  });

  it('skips route discovery outside the public tunnel domain', async () => {
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: new URL('https://lan.example.test/t/bliss-kind-drift/'),
    });
    const fetchMock = vi.fn();
    vi.stubGlobal('fetch', fetchMock);

    expect(shouldUseTunnelRouteSelection()).toBe(false);
    await expect(discoverTunnelRoutes(5)).resolves.toBeNull();
    await expect(ensureTunnelRoute()).resolves.toBeNull();
    expect(fetchMock).not.toHaveBeenCalled();
  });

  it('treats the current domain as the only node when no peer nodes are available', async () => {
    const candidatesResponse = () => ({
      ok: true,
      json: async () => ({
        route_session_id: 'rts_center',
        subdomain: 'bliss-kind-drift',
        route_token: 'route-token',
        peers: [
          {
            id: 'center',
            public_base_url: 'https://tunnel.kirov-opensource.com',
            public_ws_url: 'wss://tunnel.kirov-opensource.com',
            probe_url: 'https://tunnel.kirov-opensource.com/_wms/probe',
            desktop_rtt_ms: 42,
            load_score: 0,
            weight: 100,
          },
        ],
      }),
    });
    const fetchMock = vi.fn()
      .mockResolvedValueOnce(candidatesResponse())
      .mockResolvedValueOnce({ ok: true })
      .mockResolvedValueOnce(candidatesResponse())
      .mockResolvedValueOnce({ ok: true });
    vi.stubGlobal('fetch', fetchMock);

    const discovery = await discoverTunnelRoutes(1);

    expect(hasSelectableRoutePeers(discovery)).toBe(false);
    await expect(ensureTunnelRoute()).resolves.toBeNull();
    expect(fetchMock).not.toHaveBeenCalledWith(
      '/api/tunnel/route/bliss-kind-drift/select',
      expect.anything(),
    );
  });

  it('does not reuse an in-memory route for a different share subdomain', () => {
    setTunnelRouteForTests({
      subdomain: 'bliss-kind-drift',
      selected_peer_id: 'eu-1',
      api_base_url: 'https://eu-1.tunnel.kirov-opensource.com:8443/t/bliss-kind-drift/api',
      ws_base_url: 'wss://eu-1.tunnel.kirov-opensource.com:8443/t/bliss-kind-drift/ws',
      route_token: 'route-token',
      expires_at: Date.now() + 600_000,
    });
    Object.defineProperty(window, 'location', {
      configurable: true,
      value: new URL('https://tunnel.kirov-opensource.com/t/other-share/'),
    });

    expect(getTunnelRoute()).toBeNull();
  });

  it('measures a peer five times and reports the median latency', async () => {
    const fetchMock = vi.fn().mockResolvedValue({ ok: true });
    vi.stubGlobal('fetch', fetchMock);
    const now = vi.spyOn(performance, 'now');
    now
      .mockReturnValueOnce(0).mockReturnValueOnce(50)
      .mockReturnValueOnce(100).mockReturnValueOnce(140)
      .mockReturnValueOnce(200).mockReturnValueOnce(230)
      .mockReturnValueOnce(300).mockReturnValueOnce(320)
      .mockReturnValueOnce(400).mockReturnValueOnce(440);

    const option = await measurePeerMedianLatency(
      {
        id: 'aliyun-cn-1',
        public_base_url: 'https://cn-1.tunnel.kirov-opensource.com:39384',
        public_ws_url: 'wss://cn-1.tunnel.kirov-opensource.com:39384',
        probe_url: 'https://cn-1.tunnel.kirov-opensource.com:39384/_wms/probe',
        desktop_rtt_ms: 10,
        load_score: 0,
        weight: 80,
      },
      'rts_1',
      'route-token',
      5,
    );

    expect(fetchMock).toHaveBeenCalledTimes(5);
    expect(option.samples_ms).toEqual([50, 40, 30, 20, 40]);
    expect(option.median_browser_rtt_ms).toBe(40);
    expect(option.reachable).toBe(true);
  });

  it('selects a manually chosen peer by submitting only that peer measurement', async () => {
    const fetchMock = vi.fn().mockResolvedValue({
      ok: true,
      json: async () => ({
        selected_peer_id: 'center',
        api_base_url: 'https://tunnel.kirov-opensource.com/t/bliss-kind-drift/api',
        ws_base_url: 'wss://tunnel.kirov-opensource.com/t/bliss-kind-drift/ws',
        route_token: 'center-token',
        expires_in_secs: 600,
      }),
    });
    vi.stubGlobal('fetch', fetchMock);

    const discovery: TunnelRouteDiscovery = {
      route_session_id: 'rts_manual',
      route_token: 'route-token',
      subdomain: 'bliss-kind-drift',
      options: [
        {
          peer: {
            id: 'aliyun-cn-1',
            public_base_url: 'https://cn-1.tunnel.kirov-opensource.com:39384',
            public_ws_url: 'wss://cn-1.tunnel.kirov-opensource.com:39384',
            probe_url: 'https://cn-1.tunnel.kirov-opensource.com:39384/_wms/probe',
            desktop_rtt_ms: 10,
            load_score: 0,
            weight: 80,
          },
          samples_ms: [10, 11, 9, 10, 12],
          median_browser_rtt_ms: 10,
          reachable: true,
        },
        {
          peer: {
            id: 'center',
            public_base_url: 'https://tunnel.kirov-opensource.com',
            public_ws_url: 'wss://tunnel.kirov-opensource.com',
            probe_url: 'https://tunnel.kirov-opensource.com/_wms/probe',
            desktop_rtt_ms: 250,
            load_score: 0,
            weight: 100,
          },
          samples_ms: [80, 90, 70, 85, 75],
          median_browser_rtt_ms: 80,
          reachable: true,
        },
      ],
    };

    const route = await selectTunnelRoute(discovery, 'center');
    const body = JSON.parse(fetchMock.mock.calls[0][1].body as string);

    expect(route?.selected_peer_id).toBe('center');
    expect(fetchMock.mock.calls[0][0]).toBe('/api/tunnel/route/bliss-kind-drift/select');
    expect(body).toEqual({
      route_session_id: 'rts_manual',
      measurements: [
        { peer_id: 'center', browser_rtt_ms: 80, ok: true },
      ],
    });
  });

  describe('URL validation and security guards', () => {
    it('validates scheme, credentials, IP literals, private hosts, and trusted domain / origin', () => {
      expect(isValidTunnelUrl('https://kirov-opensource.com/t/a', 'https:')).toBe(true);
      expect(isValidTunnelUrl('https://eu-1.tunnel.kirov-opensource.com:8443/t/a', 'https:')).toBe(true);
      expect(isValidTunnelUrl('wss://eu-1.tunnel.kirov-opensource.com:8443/t/a/ws', 'wss:')).toBe(true);

      // Wrong protocols
      expect(isValidTunnelUrl('http://tunnel.kirov-opensource.com/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('wss://tunnel.kirov-opensource.com/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('ws://tunnel.kirov-opensource.com/t/a/ws', 'wss:')).toBe(false);
      expect(isValidTunnelUrl('https://tunnel.kirov-opensource.com/t/a/ws', 'wss:')).toBe(false);

      // Embedded credentials
      expect(isValidTunnelUrl('https://user:pass@tunnel.kirov-opensource.com/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('wss://token@tunnel.kirov-opensource.com/t/a/ws', 'wss:')).toBe(false);

      // IP literals and private/loopback hosts
      expect(isValidTunnelUrl('https://167.235.103.66:8443/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://127.0.0.1/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://[::1]/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://localhost/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://node.localhost/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://node.local/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://node.internal/t/a', 'https:')).toBe(false);

      // Untrusted domains
      expect(isValidTunnelUrl('https://evil.example.com/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://evil-kirov-opensource.com/t/a', 'https:')).toBe(false);
      expect(isValidTunnelUrl('https://kirov-opensource.com.evil.com/t/a', 'https:')).toBe(false);

      // Allows window.location.origin when on a non-IP, non-private HTTPS origin
      Object.defineProperty(window, 'location', {
        configurable: true,
        value: new URL('https://relay.custom-domain.example:8443/t/a/'),
      });
      expect(isValidTunnelUrl('https://relay.custom-domain.example:8443/t/a/api', 'https:')).toBe(true);
      expect(isValidTunnelUrl('wss://relay.custom-domain.example:8443/t/a/ws', 'wss:')).toBe(true);
      expect(isValidTunnelUrl('https://other.custom-domain.example:8443/t/a/api', 'https:')).toBe(false);
    });

    it('filters out untrusted or IP-literal peers during discoverTunnelRoutes without probing them', async () => {
      const fetchMock = vi.fn()
        .mockResolvedValueOnce({
          ok: true,
          json: async () => ({
            route_session_id: 'rts_filter',
            subdomain: 'bliss-kind-drift',
            route_token: 'route-token',
            peers: [
              {
                id: 'bad-ip',
                public_base_url: 'https://167.235.103.66:8443',
                public_ws_url: 'wss://167.235.103.66:8443',
                probe_url: 'https://167.235.103.66:8443/_wms/probe',
                load_score: 0,
                weight: 10,
              },
              {
                id: 'bad-evil',
                public_base_url: 'https://evil.attacker.test',
                public_ws_url: 'wss://evil.attacker.test',
                probe_url: 'https://evil.attacker.test/_wms/probe',
                load_score: 0,
                weight: 10,
              },
              {
                id: 'bad-http',
                public_base_url: 'http://eu.tunnel.kirov-opensource.com',
                public_ws_url: 'ws://eu.tunnel.kirov-opensource.com',
                probe_url: 'http://eu.tunnel.kirov-opensource.com/_wms/probe',
                load_score: 0,
                weight: 10,
              },
              {
                id: 'good-eu',
                public_base_url: 'https://eu.tunnel.kirov-opensource.com',
                public_ws_url: 'wss://eu.tunnel.kirov-opensource.com',
                probe_url: 'https://eu.tunnel.kirov-opensource.com/_wms/probe',
                load_score: 0,
                weight: 10,
              },
            ],
          }),
        })
        .mockResolvedValueOnce({ ok: true });
      vi.stubGlobal('fetch', fetchMock);

      const discovery = await discoverTunnelRoutes(1);

      expect(discovery?.options).toHaveLength(1);
      expect(discovery?.options[0].peer.id).toBe('good-eu');
      // Only candidates API + 1 probe for good-eu (invalid peers were never probed)
      expect(fetchMock).toHaveBeenCalledTimes(2);
      expect(fetchMock.mock.calls[1][0]).toContain('https://eu.tunnel.kirov-opensource.com/_wms/probe');
    });

    it('rejects selectTunnelRoute responses containing untrusted or insecure URLs', async () => {
      const fetchMock = vi.fn().mockResolvedValue({
        ok: true,
        json: async () => ({
          selected_peer_id: 'eu-1',
          api_base_url: 'https://evil.attacker.test/api',
          ws_base_url: 'wss://evil.attacker.test/ws',
          route_token: 'tok',
          expires_in_secs: 600,
        }),
      });
      vi.stubGlobal('fetch', fetchMock);

      const discovery: TunnelRouteDiscovery = {
        route_session_id: 'rts_1',
        subdomain: 'bliss-kind-drift',
        route_token: 'route-token',
        options: [
          {
            peer: {
              id: 'eu-1',
              public_base_url: 'https://eu-1.tunnel.kirov-opensource.com',
              public_ws_url: 'wss://eu-1.tunnel.kirov-opensource.com',
              probe_url: 'https://eu-1.tunnel.kirov-opensource.com/_wms/probe',
              load_score: 0,
              weight: 10,
            },
            samples_ms: [20],
            median_browser_rtt_ms: 20,
            reachable: true,
          },
        ],
      };

      const route = await selectTunnelRoute(discovery, 'eu-1');
      expect(route).toBeNull();
      expect(getTunnelRoute()).toBeNull();
      expect(sessionStorage.getItem('wm_tunnel_route')).toBeNull();
    });

    it('clears invalid cached routes from sessionStorage in getTunnelRoute', () => {
      const invalidRoutes = [
        {
          subdomain: 'bliss-kind-drift',
          selected_peer_id: 'bad-ip',
          api_base_url: 'https://167.235.103.66:8443/t/bliss-kind-drift/api',
          ws_base_url: 'wss://167.235.103.66:8443/t/bliss-kind-drift/ws',
          route_token: 'tok',
          expires_at: Date.now() + 600_000,
        },
        {
          subdomain: 'bliss-kind-drift',
          selected_peer_id: 'bad-domain',
          api_base_url: 'https://evil.example.com/t/bliss-kind-drift/api',
          ws_base_url: 'wss://evil.example.com/t/bliss-kind-drift/ws',
          route_token: 'tok',
          expires_at: Date.now() + 600_000,
        },
        {
          subdomain: 'bliss-kind-drift',
          selected_peer_id: 'bad-scheme',
          api_base_url: 'http://eu.tunnel.kirov-opensource.com/t/bliss-kind-drift/api',
          ws_base_url: 'ws://eu.tunnel.kirov-opensource.com/t/bliss-kind-drift/ws',
          route_token: 'tok',
          expires_at: Date.now() + 600_000,
        },
      ];

      for (const bad of invalidRoutes) {
        sessionStorage.setItem('wm_tunnel_route', JSON.stringify(bad));
        expect(getTunnelRoute()).toBeNull();
        expect(sessionStorage.getItem('wm_tunnel_route')).toBeNull();
      }
    });
  });
});
