# Security policy

## Supported versions

The `main` branch is supported. There are no supported release branches yet.

## Reporting a vulnerability

Use GitHub private vulnerability reporting for this repository. Do not open a public issue for a vulnerability that could expose host files, escape the backing directory, or corrupt user data.

Include:

- The affected commit or version.
- The operating system and FUSE implementation.
- Reproduction steps or a proof of concept.
- The impact on file confidentiality, integrity, or availability.

Because dialupfs exposes host files through a filesystem, reports involving path traversal, symlink resolution, permissions, or write durability are security-sensitive.
