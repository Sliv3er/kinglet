"""Puts the distance of a real provider in front of the test server.

  sara 127.0.0.1:2143, nour 127.0.0.1:2144, SMTP 127.0.0.1:2025

Every answer takes 120 ms, and a new connection two more round trips, as TLS does.
"""
import asyncio

HALF = 0.06
RATE = 2_000_000  # bytes per second


async def pump(reader, writer):
    loop = asyncio.get_running_loop()
    queue = asyncio.Queue()

    async def late():
        while True:
            due, data = await queue.get()
            await asyncio.sleep(max(0, due - loop.time()))
            if not data:
                writer.close()
                return
            writer.write(data)
            await writer.drain()
    task = asyncio.create_task(late())
    free = loop.time()
    try:
        while data := await reader.read(65536):
            free = max(free, loop.time()) + len(data) / RATE
            queue.put_nowait((free + HALF, data))
    except OSError:
        pass
    queue.put_nowait((free, b""))
    await asyncio.gather(task, return_exceptions=True)


def door(port):
    async def serve(reader, writer):
        await asyncio.sleep(HALF * 4)
        try:
            r, w = await asyncio.open_connection("127.0.0.1", port)
        except OSError:
            return writer.close()
        await asyncio.gather(pump(reader, w), pump(r, writer))
    return serve


async def run():
    for near, far in ((1143, 2143), (1144, 2144), (1025, 2025)):
        await asyncio.start_server(door(near), "127.0.0.1", far)
    await asyncio.Event().wait()


if __name__ == "__main__":
    asyncio.run(run())
