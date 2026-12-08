FROM node:24-alpine

WORKDIR /app

COPY policy ./policy
COPY hub/server.mjs ./hub/server.mjs

RUN mkdir -p /data && chown -R node:node /app /data

USER node

ENV OMODE_HUB_HOST=0.0.0.0
ENV OMODE_HUB_PORT=47721
ENV OMODE_DATA_DIR=/data

EXPOSE 47721

HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
  CMD node -e "fetch('http://127.0.0.1:' + (process.env.OMODE_HUB_PORT || 47721) + '/api/v1/health').then((r) => process.exit(r.ok ? 0 : 1)).catch(() => process.exit(1))"

CMD ["node", "hub/server.mjs"]
