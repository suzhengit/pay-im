# 构建上下文:仓库根目录或 pay-service/ 均可(compose 用根目录)。
FROM maven:3.9-eclipse-temurin-21 AS build
WORKDIR /src
COPY pay-service/pom.xml .
RUN mvn -q -B dependency:go-offline
COPY pay-service/src ./src
RUN mvn -q -B package -DskipTests -Dspotless.check.skip=true \
    && cp target/pay-service-*-SNAPSHOT.jar /app.jar

FROM eclipse-temurin:21-jre
RUN apt-get update && apt-get install -y --no-install-recommends curl \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home pay
USER pay
COPY --from=build /app.jar /app/pay-service.jar
ENV JAVA_TOOL_OPTIONS="-XX:MaxRAMPercentage=75"
EXPOSE 8081
HEALTHCHECK --interval=5s --timeout=3s --retries=20 --start-period=20s \
    CMD curl -fsS http://127.0.0.1:8081/actuator/health || exit 1
ENTRYPOINT ["java", "-jar", "/app/pay-service.jar"]
