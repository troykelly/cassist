// SPDX-License-Identifier: Apache-2.0
// Takes the packets before the browser's own buffer, and gives the sound with its number.
'use strict';
let port, first, last;
// The numbers of the packets inside the decoder, in order.
const inside = [];
const counts = {given: 0, decoded: 0, holes: 0, out_of_step: 0, worst_step_frames: 0, late_numbers: 0};
const decoder = new AudioDecoder({
  output(data) {
    const frames = data.numberOfFrames;
    const planes = [0, 1].map(planeIndex => {
      const plane = new Float32Array(frames);
      data.copyTo(plane, {planeIndex: Math.min(planeIndex, data.numberOfChannels - 1), format: 'f32-planar'});
      return plane;
    });
    // Our number counts. What the decoder says is only compared with it.
    const frame = inside.shift();
    const step = Math.round(data.timestamp * 48 / 1000) - frame;
    counts.decoded++;
    if (step) counts.out_of_step++;
    if (Math.abs(step) > Math.abs(counts.worst_step_frames)) counts.worst_step_frames = step;
    port.postMessage({frame, planes}, planes.map(plane => plane.buffer));
    data.close();
  },
  error(error) { postMessage({note: `decoder: ${error.message}`}); },
});
onmessage = ({data}) => {
  if (data.port) port = data.port;
  if (data.done) postMessage({counts: {...counts, still_inside: inside.length}});
};
onrtctransform = async ({transformer}) => {
  decoder.configure({codec: 'opus', sampleRate: 48000, numberOfChannels: 2});
  const reader = transformer.readable.getReader();
  for (;;) {
    const {value, done} = await reader.read();
    if (done) return;
    // Not passed on, so the browser plays nothing by itself.
    const stamp = value.getMetadata().rtpTimestamp ?? value.timestamp;
    if (first === undefined) { first = stamp; postMessage({note: `first time stamp ${stamp}`}); }
    if (last !== undefined && stamp > last + 960) counts.holes++;
    if (last !== undefined && stamp <= last) counts.late_numbers++;
    last = Math.max(last ?? 0, stamp);
    counts.given++;
    inside.push(stamp);
    decoder.decode(new EncodedAudioChunk({type: 'key', timestamp: stamp / 48 * 1000, data: value.data}));
  }
};
