# Running macOS on another machine

WinIOS Studio's default is a **remote Mac**: macOS runs on another machine and WinIOS
reaches it over SSH, so your PC doesn't spend CPU, RAM and disk on a macOS VM. Pick the
machine you have, then pick how your PC reaches it.

> **macOS licensing.** Apple's macOS license permits running macOS only on
> Apple-branded hardware. A real Mac (option 1) is the setup the license allows. The VM
> options (2 and 3) run macOS on non-Apple hardware, which that license does not permit.
> Nothing here contains macOS; the scripts fetch it from Apple's servers when you run
> them. You are responsible for complying with the licenses that apply to you.

## 1. A Mac

Any Mac you own, such as a Mac mini at home, or a rented cloud Mac.

1. Sign in as the account WinIOS should use.
2. System Settings → General → Sharing → turn on **Remote Login**.
3. Make it reachable (see [below](#reaching-the-mac-from-your-pc)), then enter its
   address in WinIOS Studio: Guided setup → Remote Mac.

## 2. A Proxmox VE server

[`proxmox/create-macos-vm.sh`](proxmox/create-macos-vm.sh) creates the VM. Run it on the
Proxmox host as root (Datacenter → your node → Shell):

```sh
curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/proxmox/create-macos-vm.sh
bash create-macos-vm.sh            # --help lists the options
```

- **macOS:** the newest release by default, macOS 26 Tahoe. Tahoe is the last macOS
  for Intel Macs, so a PC server can't run anything newer. `--macos sequoia` (or
  sonoma, ventura, monterey) picks an older one.
- **CPU:** works on Intel and AMD hosts with AVX2. The script picks a CPU model macOS
  accepts (Skylake on newer CPUs, Haswell-noTSX on older ones); `--cpu` overrides it.
- **Boot image:** the [OpenCore-ISO](https://github.com/LongQT-sea/OpenCore-ISO) boot
  image (MIT).
- **Recovery image:** downloaded from Apple and checked against Apple's chunklist.
- **VM:** q35/OVMF without Secure Boot, VirtIO disk and network. No Apple keys or
  kernel patches are needed.

The script prints the install steps: OpenCore menu → recovery → Disk Utility →
Reinstall macOS → create the account → Remote Login.

## 3. Another Linux server with KVM

[`docker-osx/compose.yaml`](docker-osx/compose.yaml) runs
[Docker-OSX](https://github.com/sickcodes/Docker-OSX) with the same settings WinIOS
uses on your PC:

```sh
curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/docker-osx/compose.yaml
docker compose up -d               # MACOS=sequoia docker compose up -d for another release
```

Install macOS through the console: run `ssh -L 5999:localhost:5999 <server>` and point a
VNC viewer at `localhost:5999`. The guest's SSH is port **50922** on the server.

## Reaching the Mac from your PC

Both HTTPS options below need no SSH port open to the internet. WinIOS carries SSH over
HTTPS (WebSocket) with `cloudflared`:
`ssh -o ProxyCommand="cloudflared access ssh --hostname %h" …`. In WinIOS Studio choose
Guided setup → Remote Mac → **Cloudflare Tunnel / Nginx Proxy Manager** and enter the
hostname. Doctor installs `cloudflared` on your PC (`winget install
Cloudflare.cloudflared`).

### Through Nginx Proxy Manager

Use this when your web traffic already goes through Nginx Proxy Manager, whether NPM is
behind Cloudflare (proxied DNS or a tunnel that sends everything to NPM) or reachable on
443. NPM only proxies HTTP, so a small bridge turns WebSocket traffic back into SSH.

1. On a Docker host NPM can reach (usually NPM's own host), start
   [`ssh-bridge/compose.yaml`](ssh-bridge/compose.yaml)
   ([websocat](https://github.com/vi/websocat), MIT):

   ```sh
   curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/ssh-bridge/compose.yaml
   MAC_SSH=192.168.1.50:22 docker compose up -d     # option 3: <server IP>:50922
   ```

2. In NPM → **Hosts → Proxy Hosts** → Add:
   - **Domain:** e.g. `mac-ssh.example.com`.
   - **Scheme / Forward host / port:** `http`, the bridge host's IP, `8022`.
   - **Websockets Support:** on.
   - **SSL tab:** your certificate. Behind Cloudflare, an origin certificate or Let's
     Encrypt DNS challenge.
3. If the hostname goes through Cloudflare, make sure the DNS record is proxied, or the
   tunnel sends it to NPM like your other sites.

The bridge only forwards bytes. SSH stays encrypted end to end between your PC and the
Mac, and password login on the Mac is turned off.

### Cloudflare Tunnel straight to the Mac

Without NPM in the path: Cloudflare Zero Trust → **Networks → Tunnels** → your tunnel →
**Public hostnames** → add `mac-ssh.example.com` with service type **SSH** and URL
`<Mac IP>:22` (option 3: `<server IP>:50922`).

### Cloudflare Access (optional, both options)

You can put a Cloudflare Access application in front of the hostname. Sign in once on
the PC with `cloudflared access login https://mac-ssh.example.com` before connecting,
because WinIOS runs `ssh` without a window.

### Direct SSH

Use a LAN IP, a VPN address (Tailscale, WireGuard…), or a router port forward to port 22
of the Mac (50922 for option 3). Choose **Direct SSH** in Guided setup and enter the
address and port.

### Security

- WinIOS logs in with its own SSH key.
- Once the key works, Guided setup turns off password login on the Mac
  (`/etc/ssh/sshd_config.d/000-winios.conf`).
- WinIOS records the Mac's host key on the first connection. If the key changes later,
  WinIOS refuses to connect instead of trusting the new one.
