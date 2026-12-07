import { state } from "@askrjs/askr";
import { scheduleTimeout } from "@askrjs/askr/fx";
import {
  Dialog,
  DialogClose,
  DialogContent,
  DialogDescription,
  DialogOverlay,
  DialogPortal,
  DialogTitle,
} from "@askrjs/ui";
import { Block, Button, Field, FieldError, Form, Input, Label } from "@askrjs/themes/components";

import { createDatabaseMutation } from "@/features/query/query-actions";
import { apiErrorMessage } from "@/shared/errors/api";

interface CreateDatabaseDialogProps {
  onClose: () => void;
  onCreated: (name: string) => Promise<void>;
}

type CreateDatabaseResult = { database: string } | { error: string };
type ReviewedSubmitEvent = SubmitEvent & {
  agentInvoked?: boolean;
  respondWith?: (result: Promise<CreateDatabaseResult>) => void;
};

const databaseFormTool = {
  toolname: "cassie_prepare_create_database",
  tooldescription: "Prefill a database name for the operator to review and submit.",
};

export function CreateDatabaseDialog({ onClose, onCreated }: CreateDatabaseDialogProps) {
  const createDatabase = createDatabaseMutation();
  const [name, setName] = state("");
  const [error, setError] = state<string | null>(null);

  async function create(databaseName: string): Promise<CreateDatabaseResult> {
    if (!/^[A-Za-z_][A-Za-z0-9_]*$/.test(databaseName)) {
      const error =
        "Use a letter or underscore first, followed by letters, numbers, or underscores.";
      setError(error);
      return { error };
    }
    if (createDatabase.pending) return { error: "A database creation is already in progress." };

    setError(null);
    try {
      const database = await createDatabase.execute(databaseName);
      await onCreated(database.name);
      return { database: database.name };
    } catch (caught) {
      const error = apiErrorMessage(caught);
      setError(error);
      return { error };
    }
  }

  function handleSubmit(event: ReviewedSubmitEvent) {
    event.preventDefault();
    const form = event.target instanceof HTMLFormElement ? event.target : null;
    const input = form ? new FormData(form).get("database") : name();
    const result = create(typeof input === "string" ? input.trim() : "");
    const reviewed = event.agentInvoked === true && typeof event.respondWith === "function";
    if (reviewed) event.respondWith?.(result);
    void result.then((response) => {
      if (!("database" in response)) return;
      if (reviewed && form) {
        // Native WebMCP must receive the promise result before removing its form.
        scheduleTimeout(0, () => {
          if (form.isConnected) onClose();
        });
      } else {
        onClose();
      }
    });
  }

  return (
    <Dialog open onOpenChange={(open) => !open && onClose()}>
      <DialogPortal>
        <DialogOverlay />
        <DialogContent>
          <DialogTitle>Create database</DialogTitle>
          <DialogDescription>Create a database and open its first query tab.</DialogDescription>
          <Form {...databaseFormTool} class="cassie-query-dialog-form" onSubmit={handleSubmit}>
            <Field invalid={error() !== null}>
              <Label for="create-database-name">Database name</Label>
              <Input
                id="create-database-name"
                name="database"
                autocomplete="off"
                required
                disabled={createDatabase.pending}
                value={name()}
                onInput={(event) => setName((event.target as HTMLInputElement).value)}
              />
              {error() ? <FieldError>{error()}</FieldError> : null}
            </Field>
            <Block direction="row" gap="md" justify="end">
              <DialogClose asChild>
                <Button
                  type="button"
                  variant="ghost"
                  disabled={createDatabase.pending}
                  onPress={onClose}
                >
                  Cancel
                </Button>
              </DialogClose>
              <Button type="submit" variant="primary" disabled={createDatabase.pending}>
                {createDatabase.pending ? "Creating…" : "Create database"}
              </Button>
            </Block>
          </Form>
        </DialogContent>
      </DialogPortal>
    </Dialog>
  );
}
