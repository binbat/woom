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
  framesReceived?: number
  keyFramesDecoded?: number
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
      framesReceived: inbound ? stat.framesReceived : undefined,
      keyFramesDecoded: inbound ? stat.keyFramesDecoded : undefined,
    })
  })
  return samples
}

export function preferPublishCodecs(pc: RTCPeerConnection) {
  const capabilities = RTCRtpSender.getCapabilities?.('video')
  if (!capabilities) return
  // Prefer interoperable, recordable codecs while keeping every supported
  // codec (including H265/AV1) available for negotiation with the server.
  const rank = (mimeType: string) => {
    const normalized = mimeType.toLowerCase()
    if (normalized === 'video/h264') return 0
    if (normalized === 'video/vp9') return 1
    return 2
  }
  const codecs = [...capabilities.codecs].sort(
    (a, b) => rank(a.mimeType) - rank(b.mimeType)
  )
  if (!codecs.length) return
  for (const transceiver of pc.getTransceivers()) {
    if (transceiver.receiver.track.kind === 'video') {
      transceiver.setCodecPreferences?.(codecs)
    }
  }
}
