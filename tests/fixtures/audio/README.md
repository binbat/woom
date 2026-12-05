Synthetic 440 Hz stereo tone, encoded with libopus at 24 kbit/s; no meeting
speech or credentials. `tone.ogg` remuxes exactly the packets in the three
fMP4 fragments, requests mono output, and preserves the 312-sample pre-skip.
`live777-init.mp4` contains only Live777's audio track configuration (no media)
and covers compatibility with its padded `smhd` box.

Generate the DASH tone fixtures with:

```sh
ffmpeg -f lavfi -i 'sine=frequency=440:sample_rate=48000:duration=0.6' \
  -ac 2 -c:a libopus -b:a 24k -f dash -dash_segment_type mp4 \
  -seg_duration 0.3 -init_seg_name init.mp4 \
  -media_seg_name 'segment-$Number$.m4s' manifest.mpd
```

FFmpeg is used only to generate test media; tests and production do not invoke it.
