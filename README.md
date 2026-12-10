# Bell Linux 🔔

No apt, no dpkg, no snaps, no systemd. Bell uses OpenRC, gets every package from GURT, and configures the whole system from declarative `.bell` files. Packages come from [GURT](https://github.com/clrealy/GURT).

## The `.bell` format

```bell
# /etc/system.bell
hostname / pompompurin /
timezone / America/New_York /

user /
  name / clearly124 /
  shell / tstshell /
  groups /
    wheel
    video
  /
/

pkgs /
  linux-gurt
  firefox:gurt;pacman   # GURT's pacman-sourced build
  tstshell
  openssh
/

services /
  sshd
  NetworkManager
/
```

- `key /` opens a block, a line with just `/` closes it
- `key / value /` is the one-line version
- `#` starts a comment (at the start of a line or after a space)
- blocks can nest
- packages are `name:repo;build`, and a bare `name` means `name:gurt`
- `\/` is a literal `/` value

There's an interactive tutorial in [`docs/tutorial.html`](docs/tutorial.html).

## The `bell` tool

Lives in [`bell/`](bell). Rust, zero dependencies.

```sh
cd bell && cargo build --release

bell check  system.bell   # find errors, with line numbers
bell plan   system.bell   # show what would change
bell apply  system.bell   # make the system match (asks first, -y to skip)
bell rollback             # go back to the previous generation
bell generations          # list saved generations
```

Every command takes `--root DIR` to work on a system mounted somewhere else (an install target or an ISO rootfs). Commands then run through `chroot DIR`.

### What `apply` does

| Key | Effect |
| --- | --- |
| `pkgs` | `gurt install <name>` (plus `--source <build>` when a build is given). Packages removed from the file get `gurt remove`d. |
| `hostname` | writes `/etc/hostname`, and sets the running hostname on a live system |
| `timezone` | links `/etc/localtime` to `/usr/share/zoneinfo/<zone>` and writes `/etc/timezone` |
| `services` | `rc-update add <name> default` (and starts it on a live system). Services removed from the file get `rc-update del`ed, but only ones bell turned on itself. |
| `user` | `useradd -m`, or `usermod` to fix the shell or groups. Groups that don't exist get `groupadd`ed. Users are never deleted. |

Other top-level keys are parsed and kept, and `apply` warns that it skips them.

Installs run first and removals last, so a failure never leaves you with less than you had. Package progress is saved after every step to `/var/lib/bell/state.bell`, so a failed apply picks up where it stopped. Each successful apply saves the config to `/var/lib/bell/generations/N.bell`.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
