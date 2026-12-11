import { type APIRequestContext, expect } from '@playwright/test'

export async function endMeeting(
  request: APIRequestContext,
  roomId: string,
  token: string
): Promise<void> {
  const response = await request.post(`/room/${roomId}/end`, {
    headers: { Authorization: `Bearer ${token}` },
  })
  expect(response.status()).toBe(204)
}

export async function endMeetingBestEffort(
  request: APIRequestContext,
  roomId: string,
  token: string
): Promise<void> {
  await request
    .post(`/room/${roomId}/end`, {
      headers: { Authorization: `Bearer ${token}` },
    })
    .catch(() => {})
}
