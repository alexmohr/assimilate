<!--
SPDX-License-Identifier: Apache-2.0
SPDX-FileCopyrightText: 2026 Alexander Mohr
-->

# Locations

A location is a place your machines stand in, such as an office, your home or a data center. The [protection score](protection-score.md#what-counts-as-offsite) uses it to tell whether a backup is offsite: a copy counts when its repository is in another location than the host it was taken from.

![The list of locations, each with the machines in it](assets/screenshots/locations.png)

The list is your own and starts empty. Only admins can change it.

## Manage the list

Open **Settings > Locations**.

- **New** adds a location. Two locations cannot have the same name, and case makes no difference: `office` is the same as `Office`.
- **Rename** changes the name for every machine in the location.
- **Delete** removes a location. It is available once no machine is in it.

## Set where a machine is

Every agent, repository host and dependency is on a [machine](power-management.md#machines), and the location belongs to that machine.

1. Open the machine from any of its roles: an agent's **Settings > Power & dependencies**, or the **Power & dependencies** section of a repository host or a dependency.
2. Under **Location**, click **Edit**.
3. Choose a location. **Add new location...** adds one to the list and uses it here.
4. Click **Save**.

Set it for the host you back up and for the repository host it backs up to. Offsite is a comparison of the two, so while either is **Not set**, the score cannot tell, unless the repository is at a [hosting provider](provider-guides.md) or has a current [copy in S3 storage](offsite-copies.md).

!!! tip
    Choose locations that would not be lost together. Two buildings on one site may share a fire, a flood or a power line.

## Related pages

- [Protection Score](protection-score.md)
- [Repository Hosts](repository-hosts.md)
- [Offsite Copies](offsite-copies.md)
