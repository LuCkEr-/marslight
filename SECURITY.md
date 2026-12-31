# Security

## Report a problem

Please do not describe an unfixed vulnerability in a public issue. Use
**Report a vulnerability** on the Security tab of the repository. If that is
not available, open an issue that only says you have a security report and
asks for a private contact.

Include the version, the system and the steps. Remove PINs, `identity.toml`
and addresses from logs first. Only the latest release receives fixes.

## What Marslight protects

- Pairing saves the certificate of the host. Later connections to that host
  must present the same one. A device that takes over the address is refused.
- The client key in `identity.toml` gives access to every paired computer.
  On Linux only its owner can read the file. On Windows it has the permissions
  of the user's profile directory. A `portable` directory has those of the
  drive it is on.
- Access is always granted on the host, by typing the code there.
- Updates are signed. Marslight only installs one that is newer than itself and
  has a valid signature by a key that is part of the program, wherever the file
  came from. Someone who controls the network or the releases on GitHub can keep
  updates away, but cannot install anything.
- The update of the `.deb` runs as root and trusts nothing that it gets from the
  user. It checks a private copy of the package and leaves the rest to `apt`.

## What it does not protect

- The GameStream protocol sends server information over plain HTTP before a
  computer is paired. Others on the network can read that and can answer in
  place of a computer you have not paired yet.
- Whether video, sound and input are encrypted depends on what the host
  negotiates. Do not expose a host to the internet directly. Use a VPN.
- Whoever has the private key for updates and can change the releases can
  install programs through them. [docs/releasing.md](docs/releasing.md#the-signing-key)
  says how it is kept and replaced.
- The Windows programs have no certificate that Windows knows, so Windows cannot
  tell who made a first download. The [manual](docs/usage.md#install) shows how
  to check it.
- A paired host controls what it sends. The video decoders and the network
  core parse that data in C and C++ as well as Rust, inside the Marslight
  process and with your permissions. Pair only with computers you trust.

## Dependencies

CI checks `Cargo.lock` against the RustSec database every week.
[deny.toml](deny.toml) lists each accepted advisory with its reason.
