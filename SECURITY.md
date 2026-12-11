# Security policy

## Reporting a vulnerability

Please **don't open a public issue** for a security problem. Report it privately
through GitHub: open the repository's **Security** tab and choose
[**Report a vulnerability**](https://github.com/music-machines/libs/security/advisories/new).
Only the maintainers can see the report.

Include what you found, how to reproduce it, the version or commit, and what an
attacker could do with it.

This is a volunteer project. We aim to acknowledge a report within a week and to
tell you what we plan to do within a month. We'll credit you in the fix unless you
prefer not to be named. Please give us a reasonable time to fix the problem before
you disclose it publicly.

## Supported versions

There are no releases yet. Only the latest commit on `main` receives fixes.

## Scope

In scope: every crate and package in this repository, especially the code that
parses audio files, project assets and RPC messages, all of which are untrusted
input.
