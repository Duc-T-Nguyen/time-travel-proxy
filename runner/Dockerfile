FROM python:3.12-slim
WORKDIR /app
COPY pyproject.toml ./
COPY replay_engine ./replay_engine
ENV PYTHONPATH=/app
EXPOSE 8081
CMD ["python3", "-m", "replay_engine.cli", "serve", "--host", "0.0.0.0", "--port", "8081", "--seed-if-empty"]
