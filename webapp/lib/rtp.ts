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

function videoCodecs(endpoint?: typeof RTCRtpSender | typeof RTCRtpReceiver) {
  try {
    return endpoint?.getCapabilities?.('video')?.codecs ?? []
  } catch {
    // Older WebRTC implementations may fail to query capabilities.
    return []
  }
}

// Keep diagnostics to codec names and well-defined parameters. Never include
// raw fmtp, which may contain parameter sets, or browser error text with SDP.
function videoCodecMetadata(encoding: string, fmtp = '') {
  const profileLevelId = fmtp
    .match(/(?:^|;)\s*profile-level-id=([a-f\d]{6})\s*(?:;|$)/i)?.[1]
    .toLowerCase()
  const packetizationMode = fmtp.match(
    /(?:^|;)\s*packetization-mode=([012])\s*(?:;|$)/i
  )?.[1]
  return {
    codec: /^[\w.-]{1,24}$/.test(encoding) ? encoding.toLowerCase() : 'unknown',
    profileLevelId,
    packetizationMode,
  }
}

export function videoOfferDiagnostics(sdp = '') {
  const capabilities = (codecs: RTCRtpCodec[]) =>
    codecs.map(codec =>
      videoCodecMetadata(codec.mimeType.split('/')[1] ?? '', codec.sdpFmtpLine)
    )
  const video = sdp
    .split(/(?:^|\r?\n)m=/)
    .find(line => line.startsWith('video '))
  const offeredCodecs = Array.from(
    (video ?? '').matchAll(/^a=rtpmap:(\d{1,3}) ([\w.-]+)\/\d+/gm),
    ([, payloadType, encoding]) => {
      const fmtp = video?.match(
        new RegExp(`^a=fmtp:${payloadType} (.*)`, 'm')
      )?.[1]
      return {
        payloadType: Number(payloadType),
        ...videoCodecMetadata(encoding, fmtp),
      }
    }
  )
  return {
    senderVideoCodecs: capabilities(videoCodecs(globalThis.RTCRtpSender)),
    receiverVideoCodecs: capabilities(videoCodecs(globalThis.RTCRtpReceiver)),
    offeredCodecs,
  }
}

export function preferPublishCodecs(
  pc: RTCPeerConnection,
  baseline = false
): boolean {
  const transceiver = pc
    .getTransceivers()
    .find(item => item.receiver.track.kind === 'video')
  if (!transceiver?.setCodecPreferences) return !baseline
  const sender = videoCodecs(globalThis.RTCRtpSender)
  if (baseline) {
    // Use a browser-advertised H.264 Baseline or Constrained Baseline entry
    // shared by sender and receiver, with no auxiliary video codecs.
    const codecKey = (codec: RTCRtpCodec) => {
      const { profileLevelId, packetizationMode } = videoCodecMetadata(
        'h264',
        codec.sdpFmtpLine
      )
      if (
        codec.mimeType.toLowerCase() !== 'video/h264' ||
        codec.clockRate !== 90_000 ||
        packetizationMode !== '1' ||
        !profileLevelId?.startsWith('42')
      )
        return
      const constraints = Number.parseInt(profileLevelId.slice(2, 4), 16)
      if ((constraints & 0x4f) === 0 || (constraints & 0x4f) === 0x40)
        return profileLevelId
    }
    const receiveProfiles = new Set(
      videoCodecs(globalThis.RTCRtpReceiver).map(codecKey)
    )
    const codec = sender.find(codec => {
      const profile = codecKey(codec)
      return profile !== undefined && receiveProfiles.has(profile)
    })
    if (!codec) return false
    transceiver.setCodecPreferences([codec])
    return true
  }

  // Prefer interoperable, recordable codecs while keeping every supported
  // codec (including H265/AV1) available for negotiation with the server.
  const rank = (mimeType: string) => {
    const normalized = mimeType.toLowerCase()
    if (normalized === 'video/h264') return 0
    if (normalized === 'video/vp9') return 1
    return 2
  }
  const codecs = [...sender].sort((a, b) => rank(a.mimeType) - rank(b.mimeType))
  if (codecs.length) transceiver.setCodecPreferences(codecs)
  return true
}
