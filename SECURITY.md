# Security policy

droidstate changes Android devices and installs APKs on them, so problems
that could harm a device or let a profile or download do more than it says
matter a lot. Examples: a profile that runs commands it shouldn't, a way to
install an APK that doesn't match its pin, undo that can't restore something
it reported as undoable, or a vulnerable dependency.

## Reporting

Please report privately through
[GitHub's private vulnerability reporting](https://github.com/Layfate/droidstate/security/advisories/new)
instead of opening an issue. Include the droidstate version, the profile
(or the smallest one that shows the problem), and what happened.

You'll get a reply within a week. Fixes go into a patch release; its
CHANGELOG entry credits you unless you'd rather it didn't.

## Supported versions

Only the latest release gets security fixes.

## Verifying a download

Every release archive has signed build provenance. To check that a file was
built by this repository's release workflow from the tagged commit:

```sh
gh attestation verify droidstate-v0.4.1-x86_64-unknown-linux-gnu.tar.gz -R Layfate/droidstate
```
