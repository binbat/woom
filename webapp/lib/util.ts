function addSplitSymbol(str: string, symbol = '-'): string {
  let result = ''
  for (let i = 0; i < str.length; i++) {
    result += str.charAt(i)
    if ((i + 1) % 3 === 0 && i !== str.length - 1) {
      result += symbol
    }
  }
  return result
}

function delSplitSymbol(str: string, symbol = '-'): string {
  return str.replaceAll(symbol, '')
}

function hasWebRtc(): boolean {
  return typeof RTCPeerConnection === 'function'
}

const isFullscreenSupported =
  typeof document.exitFullscreen === 'function' &&
  typeof document.body.requestFullscreen === 'function'

const isPictureInPictureSupported =
  typeof document.exitPictureInPicture === 'function' &&
  typeof HTMLVideoElement.prototype.requestPictureInPicture === 'function'

const isMobile = /Mobi|Android|iPhone|iPad|HarmonyOS|HMSCore/i.test(
  navigator.userAgent
)

const isScreenShareSupported = !isMobile

export {
  addSplitSymbol,
  delSplitSymbol,
  hasWebRtc,
  isFullscreenSupported,
  isMobile,
  isPictureInPictureSupported,
  isScreenShareSupported,
}
