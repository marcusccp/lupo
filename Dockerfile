FROM python:3.13-slim

ENV PYTHONUNBUFFERED=1 \
    PYTHONDONTWRITEBYTECODE=1

RUN apt-get update && \
    apt-get upgrade -y && \
    apt-get install -y --no-install-recommends ffmpeg && \
    rm -rf /var/lib/apt/lists/*

# yt-dlp needs a JavaScript runtime to solve YouTube's player challenges;
# without one YouTube returns few or no formats. Deno is yt-dlp's default runtime.
COPY --from=denoland/deno:bin /deno /usr/local/bin/deno

WORKDIR /app

COPY requirements.txt .
RUN pip install --no-cache-dir -r requirements.txt gunicorn

COPY . .

RUN useradd -m -u 1000 lupo && \
    mkdir -p /app/downloads && \
    chown -R lupo:lupo /app
USER lupo

# Put the lupo user's --user installs first so startup yt-dlp updates take effect.
ENV PATH=/home/lupo/.local/bin:$PATH

EXPOSE 8899

ENTRYPOINT ["sh", "/app/docker-entrypoint.sh"]
# Hosting platforms (Render, Railway, Fly) pass the port to listen on in $PORT.
CMD ["sh", "-c", "exec gunicorn -b 0.0.0.0:${PORT:-8899} -w 1 --threads 4 --timeout 600 --access-logfile - app:app"]
