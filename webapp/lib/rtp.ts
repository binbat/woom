// Export only media counters and codec metadata. SDP and ICE credentials must
// never enter browser diagnostics.
export interface RtpSample {
  direction: 'inbound' | 'outbound'
  kind: string
  codec?: string
  payloadType?: number
  packets: number
  bytes: number
  frames?: number
}

export async function sampleRtp(pc: RTCPeerConnection): Promise<RtpSample[]> {
  const stats = await pc.getStats()
  const samples: RtpSample[] = []
  stats.forEach(stat => {
    if (stat.type !== 'inbound-rtp' && stat.type !== 'outbound-rtp') return
    const inbound = stat.type === 'inbound-rtp'
    const codec = stats.get(stat.codecId)
    samples.push({
      direction: inbound ? 'inbound' : 'outbound',
      kind: stat.kind ?? stat.mediaType,
      codec: codec?.mimeType,
      payloadType: codec?.payloadType,
      packets: (inbound ? stat.packetsReceived : stat.packetsSent) ?? 0,
      bytes: (inbound ? stat.bytesReceived : stat.bytesSent) ?? 0,
      frames: inbound ? stat.framesDecoded : stat.framesEncoded,
    })
  })
  return samples
}

export function preferPublishCodecs(pc: RTCPeerConnection) {
  const capabilities = RTCRtpSender.getCapabilities?.('video')
  if (!capabilities) return
  // H264 is the interoperability default. VP9 remains a recordable fallback
  // for browsers without H264; VP8 is the last resort (not recordable).
  // Never publish H265: receivers may not support it and the SFU cannot
  // transcode it for them, even if it accepts the publisher's offer.
  const order = ['video/h264', 'video/vp9', 'video/vp8']
  const codecs = capabilities.codecs
    .filter(codec => order.includes(codec.mimeType.toLowerCase()))
    .sort(
      (a, b) =>
        order.indexOf(a.mimeType.toLowerCase()) -
        order.indexOf(b.mimeType.toLowerCase())
    )
  if (!codecs.length) throw new Error('No interoperable video codec available')
  for (const transceiver of pc.getTransceivers()) {
    if (transceiver.receiver.track.kind === 'video') {
      transceiver.setCodecPreferences?.(codecs)
    }
  }
}
