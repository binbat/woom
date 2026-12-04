FROM python:3.13-slim

WORKDIR /app
COPY qwen_api_corrector_server.py .

ENV QWEN_HOST=0.0.0.0 QWEN_PORT=6008
EXPOSE 6008

CMD ["python", "qwen_api_corrector_server.py"]
