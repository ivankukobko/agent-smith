"""The tracking service client."""

from services.base import Client

BASE_PATH = "/api/tracking"
TIMEOUT_SECS = 10
MAX_RETRIES = 6


class TrackingClient(Client):
    """Talks to the tracking service."""

    def __init__(self, session):
        super().__init__(session, BASE_PATH, timeout=TIMEOUT_SECS, retries=MAX_RETRIES)

    def get(self, item_id):
        return self.request("GET", f"{BASE_PATH}/{item_id}")

    def list(self, page=1):
        return self.request("GET", BASE_PATH, params={"page": page})
