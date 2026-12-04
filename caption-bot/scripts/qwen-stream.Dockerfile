FROM python:3.13-slim

WORKDIR /app
RUN pip install --no-cache-dir 'websockets>=13,<16'
COPY qwen_stream_ws_server.py .

ENV STT_WS_HOST=0.0.0.0 STT_WS_PORT=6009 \
    SHERPA_FALLBACK_WS_URL=ws://stt:6006
EXPOSE 6009

CMD ["python", "qwen_stream_ws_server.py"]
