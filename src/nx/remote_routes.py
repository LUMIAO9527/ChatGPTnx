"""HTTPS Wi-Fi and Tailscale forwarding for the NX Remote panel."""
from __future__ import annotations

import base64
from datetime import datetime, timedelta, timezone
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import ipaddress
import json
import re
import ssl
import threading
from urllib.parse import urlencode, urlsplit

from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.x509.oid import ExtendedKeyUsageOID, NameOID

from .credentials import assert_safe_path
from .storage import atomic_bytes


WIFI_PORT = 8767
GET_PATHS = {'/', '/native.html', '/native.js', '/mobile.css', '/icon.svg',
             '/v1/health', '/v1/hosts', '/v1/threads', '/v1/models', '/v1/events',
             '/v1/projects', '/v1/permissions'}
POST_PATHS = {'/v1/pair', '/v1/commands', '/v1/uploads', '/v1/routes/ticket', '/v1/routes/claim'}
DETAIL = re.compile(r'/v1/(threads|commands)/[^/]+(?:/(turns|items))?')
FORWARD = ('Authorization', 'Accept', 'Content-Type', 'Last-Event-ID')
CHUNK = 65536


def pem_link(pem):
    if not pem:
        return ''
    der = ssl.PEM_cert_to_DER_cert(pem)
    return base64.urlsafe_b64encode(der).rstrip(b'=').decode('ascii')


def wifi_interface():
    """Resolve the active on-link Windows IPv4 route without starting PowerShell."""
    import ctypes
    import struct

    helper = ctypes.WinDLL('iphlpapi')
    def table(api, layout):
        size = ctypes.c_uint32()
        result = api(None, ctypes.byref(size), False)
        if result != 122:
            return []
        buffer = ctypes.create_string_buffer(size.value)
        if api(buffer, ctypes.byref(size), False):
            return []
        count, = struct.unpack_from('<I',buffer)
        row_size = struct.calcsize(layout)
        return [struct.unpack_from(layout,buffer,4 + i * row_size) for i in range(count)]

    return _select_wifi_interface(table(helper.GetIpForwardTable, '<14I'),
                                  table(helper.GetIpAddrTable, '<5I2H'))


def _select_wifi_interface(routes, addresses):
    def decode(number):
        return ipaddress.IPv4Address(number.to_bytes(4,'little'))

    entries = []
    for address, interface, netmask, *_ in addresses:
        entry = ipaddress.IPv4Interface(f'{decode(address)}/{decode(netmask)}')
        if (8 <= entry.network.prefixlen <= 30 and not entry.ip.is_loopback
                and not entry.ip.is_multicast and not entry.ip.is_link_local
                and not any(entry.ip in ipaddress.IPv4Network(network)
                            for network in ('100.64.0.0/10', '198.18.0.0/15'))):
            entries.append((interface, entry))

    candidates = {}
    for dest, mask, _, hop, index, _, _, _, _, metric, *_ in routes:
        if dest or mask or not hop:
            continue
        gateway = decode(hop)
        for interface, entry in entries:
            if interface == index and gateway in entry.network:
                candidates[entry] = min(metric,candidates.get(entry,metric))
    if not candidates:
        return None
    lowest = min(candidates.values())
    preferred = [entry for entry in candidates if candidates[entry] == lowest]
    return preferred[0] if len(preferred) == 1 else None


def _write_key(path, key):
    atomic_bytes(path, key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8,
                                        serialization.NoEncryption()), private=True)


def _wifi_authority(folder, now):
    path = assert_safe_path(folder / 'authority.pem')
    key_path = assert_safe_path(folder / 'authority.key')
    if path.is_file() and key_path.is_file():
        authority = x509.load_pem_x509_certificate(path.read_bytes())
        key = serialization.load_pem_private_key(key_path.read_bytes(), None)
        if (authority.public_key() == key.public_key()
                and authority.not_valid_after_utc > now + timedelta(days=30)):
            return authority, key, path
    key = ec.generate_private_key(ec.SECP256R1())
    serial = x509.random_serial_number()
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, f'ChatGPTnx Wi-Fi {serial & 0xffffff:06X}')])
    authority = (x509.CertificateBuilder().subject_name(name).issuer_name(name)
                 .public_key(key.public_key()).serial_number(serial)
                 .not_valid_before(now - timedelta(minutes=5)).not_valid_after(now + timedelta(days=1825))
                 .add_extension(x509.BasicConstraints(ca=True, path_length=0), True)
                 .add_extension(x509.KeyUsage(digital_signature=False, content_commitment=False,
                                             key_encipherment=False, data_encipherment=False,
                                             key_agreement=False, key_cert_sign=True, crl_sign=True,
                                             encipher_only=False, decipher_only=False), True)
                 .add_extension(x509.SubjectKeyIdentifier.from_public_key(key.public_key()), False)
                 .sign(key, hashes.SHA256()))
    _write_key(key_path, key)
    atomic_bytes(path, authority.public_bytes(serialization.Encoding.PEM), private=True)
    return authority, key, path


def local_certificate(root, ip):
    folder = assert_safe_path(root / 'wifi-tls')
    folder.mkdir(parents=True, exist_ok=True)
    now = datetime.now(timezone.utc)
    authority, authority_key, authority_path = _wifi_authority(folder, now)
    key_file = assert_safe_path(folder / f'server-{ip}.key')
    cert_file = assert_safe_path(folder / f'server-{ip}.pem')
    if cert_file.is_file() and key_file.is_file():
        old = x509.load_pem_x509_certificate(cert_file.read_bytes())
        old_key = serialization.load_pem_private_key(key_file.read_bytes(), None)
        if (old.issuer == authority.subject and old.public_key() == old_key.public_key()
                and old.not_valid_after_utc > now + timedelta(days=7)):
            return cert_file, key_file, authority_path
    key = ec.generate_private_key(ec.SECP256R1())
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'ChatGPTnx Wi-Fi')])
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(authority.subject).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(minutes=5))
            .not_valid_after(min(now + timedelta(days=80), authority.not_valid_after_utc))
            .add_extension(x509.BasicConstraints(ca=False, path_length=None), True)
            .add_extension(x509.ExtendedKeyUsage([ExtendedKeyUsageOID.SERVER_AUTH]), False)
            .add_extension(x509.AuthorityKeyIdentifier.from_issuer_public_key(authority_key.public_key()), False)
            .add_extension(x509.SubjectAlternativeName([x509.IPAddress(ip)]), False)
            .sign(authority_key, hashes.SHA256()))
    _write_key(key_file, key)
    atomic_bytes(cert_file, cert.public_bytes(serialization.Encoding.PEM), private=True)
    return cert_file, key_file, authority_path


class PairProxy(ThreadingHTTPServer):
    daemon_threads = True

    def __init__(self, address, host_origin, upstream, *, subnet=None, tls=None, routes=None):
        super().__init__(address, PairRequest)
        self.origin, self.upstream, self.subnet = host_origin, upstream, subnet
        self.routes = routes
        if tls:
            self.socket = tls.wrap_socket(self.socket, server_side=True, do_handshake_on_connect=False)
        self.worker = threading.Thread(target=self.serve_forever, args=(.2,),daemon=True,name='nx-pair-proxy')
        self.worker.start()

    def verify_request(self, request, address):
        return self.subnet is None or ipaddress.ip_address(address[0]) in self.subnet

    def close(self):
        self.shutdown()
        self.server_close()


class PairRequest(BaseHTTPRequestHandler):
    protocol_version = 'HTTP/1.1'

    def log_message(self, *_):
        pass  # URLs contain single-use pairing tickets.

    def setup(self):
        self.request.settimeout(35)
        super().setup()

    def do_GET(self):
        self.proxy()
    def do_POST(self):
        self.proxy()
    def do_HEAD(self):
        self.proxy()

    def proxy(self):
        self.close_connection = True
        path = urlsplit(self.path)
        host = self.headers.get_all('Host', [])
        browser = self.headers.get('Origin')
        if (len(host) != 1 or host[0].lower() != urlsplit(self.server.origin).netloc.lower()
                or path.scheme or path.netloc or browser not in (None,self.server.origin)):
            self.send_error(403)
            return
        permitted = (path.path in POST_PATHS if self.command == 'POST' else
                     path.path in GET_PATHS or DETAIL.fullmatch(path.path))
        if not permitted:
            self.send_error(404)
            return
        lengths = self.headers.get_all('Content-Length', [])
        raw_length = lengths[0] if len(lengths) == 1 else '0'
        if len(lengths) > 1 or not raw_length.isascii() or not raw_length.isdecimal() or self.headers.get('Transfer-Encoding'):
            self.send_error(400)
            return
        length = int(raw_length)
        if length > (32 * 1024 * 1024 if path.path == '/v1/uploads' else 262144):
            self.send_error(413)
            return
        headers = {name: self.headers[name] for name in FORWARD if name in self.headers}
        upstream = http.client.HTTPConnection('127.0.0.1',self.server.upstream,timeout=35)
        try:
            upstream.putrequest(self.command,self.path,skip_accept_encoding=True)
            for name,value in headers.items():
                upstream.putheader(name,value)
            if lengths or self.command == 'POST':
                upstream.putheader('Content-Length',str(length))
            upstream.endheaders()
            while length:
                data = self.rfile.read(min(CHUNK,length))
                if not data:
                    return
                upstream.send(data)
                length -= len(data)
            response = upstream.getresponse()
        except (OSError,http.client.HTTPException):
            self.send_error(502)
            upstream.close()
            return
        try:
            catalog = None
            if self.command == 'GET' and path.path == '/v1/hosts' and response.status == 200 and self.server.routes:
                hosts = json.loads(response.read(CHUNK))
                hosts['routes'] = self.server.routes()
                catalog = json.dumps(hosts, separators=(',', ':')).encode('utf-8')
            self.send_response(response.status)
            for name,value in response.getheaders():
                skip = {'connection','transfer-encoding','server','date','keep-alive','te','trailer'}
                if catalog is not None:
                    skip.update(('content-length', 'etag'))
                if name.lower() not in skip:
                    self.send_header(name,value)
            if catalog is not None:
                self.send_header('Content-Length', str(len(catalog)))
            self.send_header('Connection','close')
            self.end_headers()
            if catalog is not None:
                self.wfile.write(catalog)
                return
            while self.command != 'HEAD':
                chunk = response.read1(CHUNK)
                if not chunk:
                    break
                self.wfile.write(chunk)
        except (OSError, ValueError, TypeError, http.client.HTTPException):
            pass
        finally:
            upstream.close()


def pair_parameters(mode,url,ticket, *, ca='', prefix=None):
    value = {'pair':ticket}
    if mode != 'tailscale':
        value['mode'] = mode
    if ca:
        value['ca'] = ca
    if mode == 'wifi' and prefix is not None:
        value['prefix'] = prefix
    return url + '/?' + urlencode(value)
