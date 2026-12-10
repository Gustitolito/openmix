# Self-host OpenMix Call

The Call server hosts the browser lobby and HTTP/WebSocket signaling. Studio and the browser exchange WebRTC media directly or through coturn. Rooms and invites live in memory and expire after the configured idle period. Restarting the Call server clears them.

## Start the stack

1. Point your DNS record at the Docker host and configure an HTTPS reverse proxy on that host. The examples use `call.example.com`.
2. From `deploy/openmix-call/`, copy the example to a private file outside the checkout.

   ```sh
   umask 077
   mkdir -p "$HOME/.config"
   cp .env.example "$HOME/.config/openmix-call.env"
   ```

   Fill in the public origin, realm, advertised TURN IP, and ICE URLs. Generate two separate values with `openssl rand -hex 32` for `HOST_API_KEY` and `TURN_SHARED_SECRET`. Use the Docker host's public IPv4 address for `TURN_EXTERNAL_IP`. If it sits behind NAT, forward the same public ports to it.
3. Run `docker compose --env-file "$HOME/.config/openmix-call.env" up -d --build` and check `docker compose --env-file "$HOME/.config/openmix-call.env" ps`.
4. Allow inbound HTTPS (TCP 443), TURN listening traffic (UDP and TCP 3478), and the configured TURN relay range (UDP 49152–49400 by default) in the host and provider firewalls. The signaling service publishes HTTP only on loopback. If you change `TURN_PORT`, update the STUN and TURN URLs to match. Keep each relay port identical on the public and container sides.

The compose template enables coturn shared-secret authentication and denies connections to loopback, private and link-local peers. Guests receive time-limited TURN credentials. The example publishes TURN over UDP and TCP. WebRTC continues to encrypt the relayed media.

## Nginx HTTPS proxy

Place the `map` in the `http` context. Include the locations in the HTTPS virtual host with its certificate configured. Match the upstream port to `CALL_HTTP_PORT`.

```nginx
map $http_upgrade $connection_upgrade {
    default upgrade;
    ''      close;
}

server {
    listen 443 ssl;
    server_name call.example.com;
    ssl_certificate     /path/to/fullchain.pem;
    ssl_certificate_key /path/to/privkey.pem;

    location /join/ {
        access_log off;
        error_log /dev/null crit;
        proxy_pass http://127.0.0.1:8910;
    }

    location /ws/ {
        proxy_pass http://127.0.0.1:8910;
        proxy_http_version 1.1;
        proxy_set_header Upgrade $http_upgrade;
        proxy_set_header Connection $connection_upgrade;
        proxy_read_timeout 90s;
    }

    location / {
        proxy_pass http://127.0.0.1:8910;
    }
}
```

Keep invite paths out of access logs at any earlier proxy or load balancer. Studio and guest WebSockets send credentials in the first text frame. The browser sends the bootstrap token in a POST body.

## Caddy HTTPS proxy

Point the site at the host's `CALL_HTTP_PORT`. Caddy provisions HTTPS and forwards WebSocket upgrades automatically. Request access logs are disabled unless configured.

```caddyfile
call.example.com {
    reverse_proxy 127.0.0.1:8910
}
```

## Verify

1. Check `curl --fail https://call.example.com/healthz`. Expect status `ok` with room and guest counts.
2. Request `POST /api/v1/rooms` without a bearer key and expect HTTP 401. Configure Studio with the HTTPS origin and the private API key, then create a room and invite.
3. Open the invite from a different network. Allow camera and microphone access and join. Confirm there is return video and tally changes when the director switches the caller on air.
4. Repeat with the Studio caller set to relay-only, or use a test browser peer configured with `iceTransportPolicy: 'relay'`. Inspect the selected ICE candidate pair via browser WebRTC diagnostics and confirm a `relay` candidate carries media. Check both the public listener and relay range if allocation succeeds but traffic stalls.
5. Rotate the invite while the guest is live. Expect the current guest session to close and the old link to fail.

For local binary development, the default origin is `http://127.0.0.1:8910`. Supply a development API key of at least 24 characters to drive the Studio REST endpoints. The explicit `--dev-insecure-ephemeral-key` flag allows startup with a generated in-memory key on a loopback listener for local smoke tests.
