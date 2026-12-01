# stiti アプリ（scripts/dist.sh の成果物を詰めるだけ）
FROM eclipse-temurin:25-jre-alpine
RUN addgroup -S stiti && adduser -S -G stiti stiti
COPY dist/lib /app/lib
COPY dist/static /app/static
ENV STATIC_DIR=/app/static HTTP_PORT=8080
USER stiti
# HTTP（画面・API・コントロールと中継の WebSocket）と STUN（UDP）
EXPOSE 8080 3478/udp
CMD ["java", "-XX:MaxRAMPercentage=70", "--sun-misc-unsafe-memory-access=allow", "-cp", "/app/lib/*", "stiti.app.Main"]
