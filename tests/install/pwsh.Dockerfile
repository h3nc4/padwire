################################################################################
FROM mcr.microsoft.com/powershell:7.5-ubuntu-24.04@sha256:042240d57ec9e47e511033b92625a8d95875ee5860af3015992c248b58a8be81

RUN apt-get update \
 && apt-get install -y --no-install-recommends openssh-client procps util-linux \
 && rm -rf /var/lib/apt/lists/*
