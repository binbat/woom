const SCREEN_STREAM_SUFFIX = '-screen'

export function screenStreamId(streamId: string) {
  return `${streamId}${SCREEN_STREAM_SUFFIX}`
}

export function isScreenStream(streamId: string) {
  return streamId.endsWith(SCREEN_STREAM_SUFFIX)
}
