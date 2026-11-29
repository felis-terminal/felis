---
title: Fix terminfo and terminal identity problems
sidebar:
  order: 9
---

Get felis's honest `TERM=xterm-felis` accepted on a host that lacks its terminfo entry, or worked around in an
application that checks terminal names instead of querying capabilities. Find your symptom below.

## Unknown terminal type or garbled ncurses rendering

Programs under felis read `TERM=xterm-felis`, so a host with no `xterm-felis` entry can leave text-mode applications
(`vim`, `htop`) refusing to start or drawing corrupted screens.

Run `felis doctor` to see whether this host has the entry and which file path it found (see
[cli.md](../reference/cli.md#doctor)). An obsolete copy in `~/.terminfo` can shadow the packaged entry.

The daemon writes the entry it carries to a `felis/terminfo/<digest>` directory under your local data directory and adds
that directory to `TERMINFO_DIRS` for every session it starts
([terminal-identity.md](../reference/terminal-identity.md#the-terminfo-entry) names the path). `felis doctor` searches
only its own lookup path, so outside a session it can report a miss that sessions do not have. When a session reports an
unknown terminal, run `echo $TERMINFO_DIRS` in that session. If it names no `felis/terminfo/` directory, the daemon
could not write the entry, and its log ([cli.md](../reference/cli.md) "Log files") says why; a daemon from an older
build lists its install tree instead, and `felis daemon stop` followed by a new window replaces it. If it does name one,
the first line of `infocmp xterm-felis` names the file that answers, which shows a stale copy under `TERMINFO` or
`~/.terminfo`; an error instead means no directory in the search holds an entry that reader can parse. On a system built
from source, compile the entry with `tic` as shown in [Install](install.md#build-from-source); for a remote host, see
the next section. An entry compiled by hand into `~/.terminfo` shadows later updates to the packaged one, so leave that
directory alone on a system where Nix manages felis.

If you cannot install terminfo entries on a remote system, configure the daemon to advertise a compatible generic
terminal identifier:

```sh
export FELIS_TERM=xterm-256color
```

For capability implications of fallback terminal names, see [terminal-identity.md](../reference/terminal-identity.md).

## A host reached by ssh reports an unknown terminal

`ssh` passes `TERM=xterm-felis` to the remote host, which usually has no such entry. felis ships an `ssh` function that
installs the entry on the remote before each interactive login. Source the file for your shell from its startup file:

```bash
# ~/.bashrc
if felis_bin=$(command -v felis); then
  while [ -L "$felis_bin" ]; do
    link=$(readlink "$felis_bin")
    case $link in /*) felis_bin=$link ;; *) felis_bin=${felis_bin%/*}/$link ;; esac
  done
  source "${felis_bin%/*/*}/share/felis/shell-integration/ssh.bash"
  unset felis_bin link
fi
```

```zsh
# ~/.zshrc
if (( $+commands[felis] )); then
  source ${commands[felis]:A:h:h}/share/felis/shell-integration/ssh.zsh
fi
```

```fish
# ~/.config/fish/config.fish
if command -q felis
    source (path resolve (command -s felis) | path dirname | path dirname)/share/felis/shell-integration/ssh.fish
end
```

With the home-manager module, set `programs.felis.enableSshIntegration = true;` instead; it sources the file in each
shell home-manager configures.

From then on, `ssh <host>` in a felis window opens a short second connection that compiles the entry into the remote
`~/.terminfo`, then logs in as usual. Where that fails, for example on a host without `tic`, it prints a warning and
logs in with `TERM=xterm-256color`. Commands such as `ssh <host> make` and `scp` run unchanged; the exact conditions are
in [terminal-identity.md](../reference/terminal-identity.md#hosts-reached-by-ssh).

The second connection authenticates like the first, so password logins are asked twice. Let the two connections share
one with multiplexing in `~/.ssh/config`:

```
Host *
  ControlMaster auto
  ControlPath ~/.ssh/control-%C
  ControlPersist 10m
```

To exclude a host, such as one whose `authorized_keys` forces a command that must not run twice, give it a fixed
terminal type:

```
Host backup
  SetEnv TERM=xterm-256color
```

Without the function, install the entry on a host once by hand:

```sh
infocmp -x xterm-felis | ssh <host> -- tic -x -
```

## On macOS, /usr/bin programs say unknown terminal but Nix ones work

macOS system utilities (such as `/usr/bin/vim` or `tput lines`) use an older ncurses that cannot read every terminfo
format. The packaged entry is compiled for it ([terminal-identity.md](../reference/terminal-identity.md)), but an older
copy you installed by hand into `~/.terminfo` shadows it. Remove any manual copies:

```sh
rm -f ~/.terminfo/x/xterm-felis ~/.terminfo/78/xterm-felis
```

Verify that system tools resolve the entry by running `TERM=xterm-felis /usr/bin/tput lines`, which should output your
window row count.

## An app gates Kitty-protocol features on the terminal's identity

Some applications check `TERM` or `TERM_PROGRAM` for specific terminal names rather than querying terminal capabilities.
Set compatibility overrides in the daemon's environment:

```fish
set -gx FELIS_TERM xterm-kitty
set -gx FELIS_TERM_PROGRAM kitty
```

Alternatively, set the environment variable per command: `TERM_PROGRAM=kitty <command>`. Common scenarios include:

- **timg renders coarse blocks instead of sharp images:** timg looks for `kitty` in `TERM` or the XTVERSION reply rather
  than probing with `a=q`, so `TERM_PROGRAM` does not reach it. Use `timg -p kitty`, or set `FELIS_TERM=xterm-kitty` as
  above. Applications that probe dynamically (such as yazi or presenterm) require no workarounds.
- **Shift+Enter in Claude Code sends a plain Enter:** Claude Code enables enhanced keyboard protocols only for
  allowlisted `TERM_PROGRAM` values. Pass `TERM_PROGRAM=kitty claude`, or rebind the specific key chord (see
  [fix-keyboard-input-problems.md](fix-keyboard-input-problems.md)).
