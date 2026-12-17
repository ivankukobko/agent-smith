"""The delivery service client."""

from services.base import Client

BASE_PATH = "/api/delivery"
TIMEOUT_SECS = 10
MAX_RETRIES = 3


class DeliveryClient(Client):
    """Talks to the delivery service."""

    def __init__(self, session):
        super().__init__(session, BASE_PATH, timeout=TIMEOUT_SECS, retries=MAX_RETRIES)

    def get(self, item_id):
        return self.request("GET", f"{BASE_PATH}/{item_id}")

    def list(self, page=1):
        return self.request("GET", BASE_PATH, params={"page": page})
