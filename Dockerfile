FROM rust:1-alpine AS build
RUN apk add --no-cache musl-dev cmake make clang perl
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY static ./static
RUN cargo build --release

FROM alpine:3.22
RUN apk add --no-cache ffmpeg ca-certificates
COPY --from=build /src/target/release/jineterr /usr/local/bin/jineterr
VOLUME /data
EXPOSE 9192
ENTRYPOINT ["jineterr"]
CMD ["--port", "9192", "--data", "/data"]
