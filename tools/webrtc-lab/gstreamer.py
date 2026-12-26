#!/usr/bin/env python3
# SPDX-License-Identifier: Apache-2.0
"""GStreamer as sender and as listener. Runs in the container that run.py starts."""
import faulthandler
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request

import gi

gi.require_version("Gst", "1.0")
gi.require_version("GstWebRTC", "1.0")
gi.require_version("GstSdp", "1.0")
from gi.repository import Gst, GstSdp, GstWebRTC  # noqa: E402

faulthandler.enable()
Gst.init(None)
OPUS = "application/x-rtp,media=audio,encoding-name=OPUS,payload=111,clock-rate=48000,encoding-params=(string)2"

HELD = []


def ask(url, token, method, body=None):
    headers = {"Authorization": f"Bearer {token}"}
    if body is not None:
        headers["Content-Type"] = "application/sdp"
    request = urllib.request.Request(url, body, headers, method=method)
    return urllib.request.urlopen(request, timeout=10)


def connect(webrtc, url, token, fingerprint):
    # It leaves out the loopback otherwise, and takes only this address then.
    # Held for good, as Python would free it under the element that uses it.
    HELD.append(webrtc.get_property("ice-agent"))
    HELD[-1].emit("add-local-ip-address", "127.0.0.1")
    promise = Gst.Promise.new()
    webrtc.emit("create-offer", None, promise)
    promise.wait()
    # Python must hold the reply: the offer lies within it.
    created = promise.get_reply()
    offer = created.get_value("offer")
    promise = Gst.Promise.new()
    webrtc.emit("set-local-description", offer, promise)
    promise.wait()
    end = time.monotonic() + 15
    while webrtc.get_property("ice-gathering-state") != GstWebRTC.WebRTCICEGatheringState.COMPLETE:
        if time.monotonic() > end:
            raise TimeoutError("candidates")
        time.sleep(0.05)
    local = webrtc.get_property("local-description")
    sdp = local.sdp.as_text()
    if fingerprint:
        # GStreamer hashes the private key too, if it stands beside the certificate.
        sdp = re.sub("(?<=a=fingerprint:sha-256 )[0-9A-F:]+", fingerprint, sdp)
    with ask(url, token, "POST", sdp.encode()) as reply:
        assert reply.status == 201
        session = urllib.request.urljoin(url, reply.headers["Location"])
        answer = reply.read()
    _, message = GstSdp.SDPMessage.new_from_text(answer.decode())
    description = GstWebRTC.WebRTCSessionDescription.new(GstWebRTC.WebRTCSDPType.ANSWER, message)
    promise = Gst.Promise.new()
    webrtc.emit("set-remote-description", description, promise)
    promise.wait()
    return session


def use_ecdsa(pipeline):
    """GStreamer makes itself an RSA certificate, which the engine cannot check."""
    pem = subprocess.run(
        ["openssl", "req", "-x509", "-newkey", "ec", "-pkeyopt", "ec_paramgen_curve:P-256", "-nodes",
         "-days", "2", "-subj", "/CN=lab", "-keyout", "-"], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        check=True).stdout.decode()

    def added(_, __, element):
        if element.get_factory() and element.get_factory().get_name() == "dtlsdec":
            element.set_property("pem", pem)

    pipeline.connect("deep-element-added", added)
    own = subprocess.run(["openssl", "x509", "-noout", "-fingerprint", "-sha256"], input=pem.encode(),
                         stdout=subprocess.PIPE, check=True).stdout.decode()
    return own.strip().split("=")[1]


def main():
    settings = json.loads(sys.argv[1])
    os.mkdir(settings["folder"])
    report = {"version": Gst.version_string()}
    sender = Gst.parse_launch(
        "webrtcbin name=w bundle-policy=max-bundle "
        "audiomixer name=m ! audio/x-raw,rate=48000,channels=2 ! audioconvert ! "
        f"opusenc bitrate=192000 ! rtpopuspay pt=111 ! {OPUS},sprop-stereo=(string)1 ! w. "
        "audiotestsrc is-live=true freq=660 volume=0.25 ! audio/x-raw,format=F32LE,rate=48000,channels=1 ! "
        "audiopanorama method=simple panorama=-1 ! queue ! m. "
        "audiotestsrc is-live=true freq=1500 volume=0.25 ! audio/x-raw,format=F32LE,rate=48000,channels=1 ! "
        "audiopanorama method=simple panorama=1 ! queue ! m."
    )
    listener = Gst.Pipeline()
    listener.add(Gst.parse_launch("webrtcbin name=w bundle-policy=max-bundle latency=100"))
    fingerprints = [use_ecdsa(sender), use_ecdsa(listener)] if settings["ecdsa"] else [None, None]
    incoming = listener.get_by_name("w")
    incoming.emit(
        "add-transceiver", GstWebRTC.WebRTCRTPTransceiverDirection.RECVONLY,
        Gst.Caps.from_string(OPUS + ",stereo=(string)1"),
    )

    def linked(_, pad):
        if pad.direction != Gst.PadDirection.SRC:
            return
        sink = Gst.parse_bin_from_description(
            "rtpopusdepay ! opusdec plc=false ! audioconvert ! audio/x-raw,format=F32LE,rate=48000,channels=2 ! "
            f"filesink location={settings['folder']}/listened.f32", True)
        listener.add(sink)
        sink.sync_state_with_parent()
        pad.link(sink.get_static_pad("sink"))

    incoming.connect("pad-added", linked)
    sessions = []
    parts = (("send", sender, settings["whip"]), ("listen", listener, settings["whep"]))
    for (name, pipeline, url), fingerprint in zip(parts, fingerprints):
        pipeline.set_state(Gst.State.PLAYING)
        # The sender asks for a negotiation only once it knows what it sends.
        time.sleep(1)
        try:
            sessions.append(connect(pipeline.get_by_name("w"), url, settings["token"], fingerprint))
            report[name] = "answered"
        except Exception as error:  # noqa: BLE001
            report[name] = repr(error)
    time.sleep(settings["seconds"])
    for name, pipeline in (("send", sender), ("listen", listener)):
        state = pipeline.get_by_name("w").get_property("connection-state")
        report[f"{name}_state"] = state.value_nick
        message = pipeline.get_bus().pop_filtered(Gst.MessageType.ERROR)
        if message:
            report[f"{name}_error"] = message.parse_error().gerror.message
    for session in sessions:
        try:
            ask(session, settings["token"], "DELETE").close()
        except urllib.error.HTTPError as error:
            # The engine drops a peer that failed.
            report["gone"] = error.code
    for pipeline in (sender, listener):
        pipeline.set_state(Gst.State.NULL)
    with open(f"{settings['folder']}/gstreamer.json", "w") as file:
        json.dump(report, file)


main()
sys.stderr.flush()
# Without the clean-up of Python, for the same reason.
os._exit(0)
