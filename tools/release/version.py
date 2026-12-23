#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""The plugin's own version, read from its source (no duplicated constant).

Reads the crate version from PLUGIN_VERSION_FILE and the descriptor's id/name from
PLUGIN_SOURCE_FILE in release.conf. Used by manifest.py (to cross-check the tag) and
by the release workflow (a dry run has no tag, so it must derive one).
"""
import os
import re
import sys

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from release_conf import REPO, conf


def descriptor():
    """A cargo plugin on oscairn-plugin: the descriptor's version is its crate's ([package] version
    in PLUGIN_VERSION_FILE), its id and name the id:/name: fields of Descriptor in PLUGIN_SOURCE_FILE."""
    c = conf()
    toml = open(os.path.join(REPO, c['PLUGIN_VERSION_FILE']), encoding='utf-8').read()
    source = open(os.path.join(REPO, c['PLUGIN_SOURCE_FILE']), encoding='utf-8').read()
    package = re.search(r'^\[package\]\s*$(.*?)(?=^\[|\Z)', toml, re.M | re.S)
    version = package and re.search(r'^version = "([^"]*)"', package.group(1), re.M)
    desc = re.search(r'const\s+DESCRIPTOR:\s*Descriptor\s*=\s*Descriptor\s*\{(.*?)\};', source, re.S)
    pid = desc and re.search(r'\bid:\s*c"([^"]*)"', desc.group(1))
    name = desc and re.search(r'\bname:\s*c"([^"]*)"', desc.group(1))
    if not all((version, pid, name)):
        sys.exit(f"version.py: no version/id/name in {c['PLUGIN_VERSION_FILE']} and {c['PLUGIN_SOURCE_FILE']}")
    return {'version': version.group(1), 'id': pid.group(1), 'name': name.group(1)}


if __name__ == '__main__':
    print(descriptor()['version'])
