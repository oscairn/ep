#!/usr/bin/env python3
# SPDX-License-Identifier: AGPL-3.0-or-later
"""Build the EP's init library: an Oscairn library archive holding the declaration of the model item type
(Types/org.oscairn.ep/model.json, oscairn RFC 0052) and one sound, "Init": the plugin with every parameter at its
default and the built-in Oscairn model.

    init_library.py <built.clap> <out.olib>

Follows the Organ's init_library.py. The host refuses a sound whose saved plugin version or audio outputs differ from
the build's, and the plugin's state is the plugin's own, so all three are read from the built .clap, loaded here with
ctypes: it must be a build this machine can run. The archive is deterministic. Only the standard library is used.
"""
import ctypes
import hashlib
import io
import json
import os
import subprocess
import sys
import zipfile

REPO = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', '..'))
PLUGIN_ID = 'org.oscairn.ep'
LIBRARY_ID = 'org.oscairn.ep.init'
SOUND_NAME = 'Init'
# The first 16 hex digits of the SHA-256 of "sound", "ep-init" and "Init" joined by NUL bytes, kept as a value so that a
# change here never moves it.
SOUND_ID = 'bf6e9556b54b4a8b'
EPOCH = (1980, 1, 1, 0, 0, 0)
TYPE_FILE = 'Types/org.oscairn.ep/model.json'


def compact(doc):
    return json.dumps(doc, separators=(',', ':'), ensure_ascii=False, allow_nan=False)


def sha256(data):
    return hashlib.sha256(data).hexdigest()


class _Version(ctypes.Structure):
    _fields_ = [('major', ctypes.c_uint32), ('minor', ctypes.c_uint32), ('revision', ctypes.c_uint32)]


class _Entry(ctypes.Structure):
    _fields_ = [('version', _Version), ('init', ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_char_p)),
                ('deinit', ctypes.CFUNCTYPE(None)), ('get_factory', ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_char_p))]


class _Descriptor(ctypes.Structure):
    _fields_ = [('clap_version', _Version)] + [(k, ctypes.c_char_p) for k in (
        'id', 'name', 'vendor', 'url', 'manual_url', 'support_url', 'version', 'description')]


class _PortInfo(ctypes.Structure):  # clap_audio_port_info_t
    _fields_ = [('id', ctypes.c_uint32), ('name', ctypes.c_char * 256), ('flags', ctypes.c_uint32),
                ('channel_count', ctypes.c_uint32), ('port_type', ctypes.c_char_p), ('in_place_pair', ctypes.c_uint32)]


_HOST_EXT = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p)
_HOST_CALL = ctypes.CFUNCTYPE(None, ctypes.c_void_p)
_WRITE = ctypes.CFUNCTYPE(ctypes.c_int64, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_uint64)


class _Host(ctypes.Structure):  # clap_host_t: offers no extensions, ignores requests
    _fields_ = [('version', _Version), ('host_data', ctypes.c_void_p)] + [(k, ctypes.c_char_p) for k in (
        'name', 'vendor', 'url', 'version_')] + [('get_extension', _HOST_EXT)] + [(k, _HOST_CALL) for k in (
        'request_restart', 'request_process', 'request_callback')]


class _OStream(ctypes.Structure):  # clap_ostream_t
    _fields_ = [('ctx', ctypes.c_void_p), ('write', _WRITE)]


def read_build(clap, plugin_id):
    """(version, [{"id", "channels", "flags"}] for each audio output, state bytes) of the plugin in the build:
    its version, its audio outputs and the state it saves with every parameter at its default."""
    lib = ctypes.CDLL(os.path.abspath(clap), mode=ctypes.RTLD_LOCAL)
    entry = _Entry.in_dll(lib, 'clap_entry')
    if not entry.init(os.path.abspath(clap).encode()):
        sys.exit(f'init_library.py: {clap}: clap_entry.init failed')
    host_ext, host_call = _HOST_EXT(lambda h, i: None), _HOST_CALL(lambda h: None)
    host = _Host(_Version(1, 2, 0), None, b'init-library', b'', b'', b'0', host_ext, host_call, host_call, host_call)
    try:
        factory = entry.get_factory(b'clap.plugin-factory')
        # clap_plugin_factory_t: get_plugin_count, get_plugin_descriptor, create_plugin
        create = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p)(
            ctypes.cast(factory, ctypes.POINTER(ctypes.c_void_p))[2])
        plugin = create(factory, ctypes.addressof(host), plugin_id.encode())
        if not plugin:
            sys.exit(f'init_library.py: {clap} has no plugin {plugin_id}')
        # clap_plugin_t: desc, plugin_data, init, destroy, ..., get_extension (10)
        pf = ctypes.cast(plugin, ctypes.POINTER(ctypes.c_void_p))
        get_ext = ctypes.CFUNCTYPE(ctypes.c_void_p, ctypes.c_void_p, ctypes.c_char_p)(pf[10])
        try:
            if not ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p)(pf[2])(plugin):
                sys.exit(f'init_library.py: {plugin_id}: init failed')
            version = ctypes.cast(pf[0], ctypes.POINTER(_Descriptor)).contents.version.decode()
            ext = get_ext(plugin, b'clap.audio-ports')
            if not ext:
                sys.exit(f'init_library.py: {plugin_id} has no audio ports')
            # clap_plugin_audio_ports_t: count, get
            fn = ctypes.cast(ext, ctypes.POINTER(ctypes.c_void_p))
            count = ctypes.CFUNCTYPE(ctypes.c_uint32, ctypes.c_void_p, ctypes.c_bool)(fn[0])(plugin, False)
            get = ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_uint32, ctypes.c_bool, ctypes.POINTER(_PortInfo))(fn[1])
            outputs = []
            for i in range(count):
                info = _PortInfo()
                if not get(plugin, i, False, ctypes.byref(info)):
                    sys.exit(f'init_library.py: audio output {i} cannot be read')
                outputs.append({'id': info.id, 'channels': info.channel_count, 'flags': info.flags})
            state_ext = get_ext(plugin, b'clap.state')
            if not state_ext:
                sys.exit(f'init_library.py: {plugin_id} has no state')
            # clap_plugin_state_t: save, load
            save = ctypes.CFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.POINTER(_OStream))(
                ctypes.cast(state_ext, ctypes.POINTER(ctypes.c_void_p))[0])
            out = bytearray()

            @_WRITE
            def write(stream, buffer, size):
                out.extend(ctypes.string_at(buffer, size))
                return size
            if not save(plugin, ctypes.byref(_OStream(None, write))):
                sys.exit(f'init_library.py: {plugin_id}: state.save failed')
            return version, outputs, bytes(out)
        finally:
            _HOST_CALL(pf[3])(plugin)
    finally:
        entry.deinit()


def build(clap):
    """{path: bytes} of the archive's files in archive order, library.json first."""
    version, outputs, state = read_build(clap, PLUGIN_ID)
    item_id = SOUND_ID
    revision = subprocess.run(('git', '-C', REPO, 'rev-parse', 'HEAD'), capture_output=True, text=True, check=True).stdout.strip()
    node_files = {  # the node's saved state, under nodes/node-1/ (PreparedInstrument 8-slot pool)
        'snapshot': b'pool 1\n1 "Init"\n0\n0\n0\n0\n0\n0\n0\n0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 \n',
        '0/snapshot': b'state 1\n',
        '0/state/plugin.id': PLUGIN_ID.encode(),
        '0/state/state.clap': state,
    }
    node = {'key': 'node-1', 'name': SOUND_NAME,
            'plugin': {'format': 'clap', 'id': PLUGIN_ID, 'version': version, 'pathHint': 'oscairn-ep.clap'},
            'engine': 'node-1', 'inputs': [], 'outputs': outputs, 'noteInputs': 1, 'noteOutputs': 0, 'assets': [],
            'enabled': True, 'sound': None}
    doc = {'format': 'oscairn.sound', 'version': 9,
           'info': {'id': item_id, 'name': SOUND_NAME, 'description': 'The electric piano at its defaults: the built-in Oscairn model.',
                    'tags': [PLUGIN_ID], 'color': '', 'revision': sha256(f'{item_id}\0revision'.encode())[:16],
                    'parent': '', 'hash': '', 'origin': None},
           'libraries': [], 'dependencies': {'items': []}, 'nodes': [node], 'wires': [], 'part': {'chain': ['node-1'], 'splits': []},
           'mappings': [], 'controls': [], 'assignments': [], 'lock': {'plugins': []}}
    # info.hash: SHA-256 over the document without its info, a blank line, then "<path> <sha256>" of each node file.
    summary = compact({**doc, 'info': None}).replace(',"info":null', ',"info":', 1) + '\n\n'
    summary += ''.join(f'{p} {sha256(d)}\n' for p, d in sorted((f'node-1/{p}', d) for p, d in node_files.items()))
    doc['info']['hash'] = sha256(summary.encode())

    folder = f'Sounds/{SOUND_NAME} {item_id}.osound'
    files = {f'{folder}/nodes/node-1/{p}': d for p, d in sorted(node_files.items())}
    files[f'{folder}/sound.json'] = (compact(doc) + '\n').encode()
    with open(os.path.join(REPO, TYPE_FILE), 'rb') as f:  # the item type this plugin's package declares
        files[TYPE_FILE] = f.read()
    manifest = {'format': 'oscairn.library', 'version': 3, 'id': LIBRARY_ID, 'name': 'EP Init',
                'kind': 'library', 'license': 'AGPL-3.0-or-later',
                'source': {'url': 'https://github.com/oscairn/ep', 'revision': revision},
                'items': [{'kind': 'sound', 'id': item_id, 'name': SOUND_NAME, 'path': folder}],
                'plugins': [], 'files': {p: sha256(d) for p, d in files.items()}}
    return {'library.json': (compact(manifest) + '\n').encode(), **files}


def archive(files):
    """The zip as bytes: the given order, fixed dates, modes and compression, so equal content is equal bytes."""
    out = io.BytesIO()
    with zipfile.ZipFile(out, 'w', zipfile.ZIP_DEFLATED) as z:
        for name, data in files.items():
            entry = zipfile.ZipInfo(name, EPOCH)
            entry.create_system = 3
            entry.external_attr = (0o100644 if name.startswith(('Types/', 'Sounds/')) else 0o600) << 16
            z.writestr(entry, data, zipfile.ZIP_DEFLATED)
    return out.getvalue()


def main():
    if len(sys.argv) != 3:
        sys.exit('usage: init_library.py <built.clap> <out.olib>')
    clap, out = sys.argv[1:]
    data = archive(build(clap))
    assert data == archive(build(clap)), 'two builds of the archive differ'
    with zipfile.ZipFile(io.BytesIO(data)) as z:
        manifest = json.loads(z.read('library.json'))
        assert manifest['id'] == LIBRARY_ID
        assert set(manifest['files']) == set(z.namelist()) - {'library.json'}
        for name, digest in manifest['files'].items():
            assert sha256(z.read(name)) == digest, f'{name}: hash differs from the manifest'
    with open(out, 'wb') as f:
        f.write(data)
    print(f'init_library.py: wrote {out} ({len(data)} bytes, sha256 {sha256(data)})')


if __name__ == '__main__':
    main()
