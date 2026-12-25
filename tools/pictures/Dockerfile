# Takes the README's pictures: builds ocode, runs it in a terminal of its own
# and draws what that terminal shows. From the root of the repository:
#
#   docker build -t ocode-pictures -f tools/pictures/Dockerfile .
#   docker run --rm -v "$PWD/docs:/out" ocode-pictures

FROM rust:1.100-slim-bookworm AS build
WORKDIR /ocode
COPY Cargo.toml Cargo.lock ./
COPY src src
COPY assets assets
RUN cargo build --release --locked

FROM python:3.12-slim-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends fonts-dejavu-core && rm -rf /var/lib/apt/lists/*
RUN pip install --no-cache-dir --disable-pip-version-check fonttools==4.69.1 pillow==13.0.0 pyte==0.8.2
COPY tools/pictures /pictures
RUN python /pictures/fonts.py
COPY src/pictures.rs /pictures/marks.rs
COPY --from=build /ocode/target/release/ocode /usr/local/bin/ocode
CMD ["python", "/pictures/pictures.py", "/out"]
